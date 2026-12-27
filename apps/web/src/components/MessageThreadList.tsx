import { Fragment, useEffect, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent, KeyboardEventHandler } from "react";

import { BotAvatar, type BotCharacterId } from "./BotAvatar";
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
  compareContributionOrder,
  isSynthesisOrBriefItem,
  partitionCollapsedThreadContributions,
} from "./threadPartition";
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
  readonly botAvatarByPrincipalId?: Readonly<Record<string, BotCharacterId>>;
  readonly briefingsById?: Readonly<Record<string, InspectorBriefingData>>;
  readonly verdictsByArtifactId?: Readonly<Record<string, InspectorVerdictData>>;
  readonly defaultVerdict?: InspectorVerdictData | null;
  readonly approvalsById?: Readonly<Record<string, CardApprovalRequestSummary>>;
  readonly disclosuresById?: Readonly<Record<string, CardDisclosureProposal>>;
  readonly toolReceiptsById?: Readonly<Record<string, InspectorToolReceipt>>;
  readonly roomTitle?: string | null;
  readonly highlightedContributionId?: string | null;
  readonly highlightedArtifactId?: string | null;
  readonly focusRequest?: {
    readonly contributionId: string;
    readonly requestId: number;
  } | null;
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

const DESK_MENTION_RE = /\B@desk\b/i;
const MENTION_SPLIT_RE = /(@[A-Za-z0-9_-]+)/g;

const LIST_CONTAINER_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "6px",
  color: "var(--nw-bone)",
  fontFamily: "var(--nw-font-ui)",
};

const GROUP_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "4px",
};

const HUMAN_ROW_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "36px minmax(0, 1fr)",
  gap: "12px",
  alignItems: "start",
  padding: "10px 12px",
  backgroundColor: "transparent",
  border: "1px solid transparent",
  borderRadius: "var(--nw-radius)",
};

const DISPATCH_CARD_STYLE: CSSProperties = {
  display: "grid",
  gridTemplateColumns: "36px minmax(0, 1fr)",
  gap: "12px",
  alignItems: "start",
  padding: "10px 12px",
  backgroundColor: "rgba(255, 255, 255, 0.018)",
  border: "1px solid transparent",
  borderRadius: "var(--nw-radius)",
};

const DISSENT_CARD_STYLE: CSSProperties = {
  ...DISPATCH_CARD_STYLE,
  border: "1px solid var(--nw-hairline)",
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

const FLUSH_REPLY_LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "4px",
};

const REPLY_LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: "2px 0 6px 18px",
  paddingLeft: "14px",
  borderLeft: "2px solid var(--nw-hairline)",
  display: "flex",
  flexDirection: "column",
  gap: "4px",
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
  color: "var(--nw-dim)",
  border: "1px solid transparent",
  borderRadius: "var(--nw-radius)",
  padding: "2px 7px",
  minHeight: "24px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.05em",
  cursor: "pointer",
  opacity: 0.9,
};

const EVIDENCE_BUTTON_STYLE: CSSProperties = {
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
  width: "36px",
  height: "36px",
  flexShrink: 0,
  display: "inline-flex",
  alignItems: "center",
  justifyContent: "center",
  backgroundColor: "var(--nw-mark-bg, var(--nw-rail-bg, #141009))",
  color: "var(--nw-bone)",
  border: "1px solid var(--nw-hairline)",
  borderRadius: "var(--nw-radius)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-note)",
  fontWeight: 600,
  lineHeight: 1,
};

const CHAT_ROW_CONTENT_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "4px",
  minWidth: 0,
};

const CHAT_BOT_TAG_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  padding: "1px 5px",
  backgroundColor: "var(--nw-amber-tint)",
  color: "var(--nw-amber)",
  border: "1px solid var(--nw-hairline-amber)",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "10px",
  fontWeight: 600,
  letterSpacing: "0.06em",
  textTransform: "uppercase",
  lineHeight: 1.2,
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

function isGenericAutoTitle(title: string, authorName: string): boolean {
  const trimmed = title.trim();
  if (!trimmed) {
    return true;
  }
  const normalized = trimmed.toLowerCase();
  const normalizedAuthor = authorName.trim().toLowerCase();
  return (
    normalized === `${normalizedAuthor} dispatch` ||
    normalized === `${normalizedAuthor} synthesis` ||
    normalized === "dispatch"
  );
}

function isHumanMessageRow(contribution: ThreadContribution): boolean {
  return contribution.kind === "message" && contribution.author.kind === "human";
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
  const micros = receipt.cost.estimated_cost_micros;
  if (!Number.isFinite(micros)) {
    return "";
  }
  const intMicros = Math.trunc(micros);
  const sign = intMicros < 0 ? "-" : "";
  const abs = Math.abs(intMicros);
  const whole = Math.floor(abs / 1_000_000);
  const frac = String(abs % 1_000_000)
    .padStart(6, "0")
    .replace(/0+$/, "")
    .padEnd(2, "0");
  const currency = receipt.cost.currency.trim();
  const numeric = `${sign}${whole}.${frac}`;
  return currency.length > 0 ? `${numeric} ${currency}` : numeric;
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
          border: `1px solid ${
            isDesk
              ? "var(--nw-hairline-amber)"
              : "var(--nw-system-blue-border, rgba(143, 178, 214, 0.4))"
          }`,
          padding: "0 4px",
        }}
      >
        {part}
      </span>
    );
  });
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function scrollAndFocusElement(element: HTMLElement): void {
  if (typeof element.scrollIntoView === "function") {
    element.scrollIntoView({
      behavior: prefersReducedMotion() ? "auto" : "smooth",
      block: "center",
    });
  }
  element.focus();
}

export interface MessageThreadListViewProps extends MessageThreadListProps {
  readonly turnExpansionOverrides?: Readonly<Record<string, boolean>>;
  readonly expandedReceiptIds?: ReadonlySet<string>;
  readonly onToggleTurnExpand?: (turnId: string, currentlyExpanded: boolean) => void;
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
  botAvatarByPrincipalId,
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
  turnExpansionOverrides = {},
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
    tuckedContributionIds,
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
    if (isSynthesisOrBriefItem(item, linkedTurn)) {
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
      !tuckedContributionIds.has(candidateRootId);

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
    replies: (repliesByRoot.get(root.contribution_id) ?? []).sort(compareContributionOrder),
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
      const ownTurn = group.root.turn_id ? turnById.get(group.root.turn_id) : undefined;
      const candidateTurns =
        ownTurn && !rootTurns.some((entry) => entry.turn_id === ownTurn.turn_id)
          ? [...rootTurns, ownTurn]
          : rootTurns;
      const hasMatchingTurn = candidateTurns.some(turnMatchesFilter);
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
                    {costDisplay ? `${costDisplay} · ` : ""}
                    {receipt.cost.duration_ms}ms
                  </span>
                  {receipt.post_revocation_redacted ? (
                    <span
                      data-receipt-redacted="true"
                      style={{
                        color: "var(--nw-amber)",
                        border: "1px solid var(--nw-hairline-amber)",
                        padding: "0 5px",
                      }}
                    >
                      Details redacted after evidence revocation
                    </span>
                  ) : null}
                  {receipt.isolation.limit_exceeded ? (
                    <span
                      data-receipt-limit-exceeded="true"
                      style={{
                        color: "var(--nw-dissent-red)",
                        border: "1px solid var(--nw-dissent-border, var(--nw-dissent-red, #F07A64))",
                        padding: "0 5px",
                      }}
                    >
                      Limit exceeded: {receipt.isolation.limit_exceeded}
                    </span>
                  ) : null}
                  {receipt.warnings.length > 0 ? (
                    <span
                      data-receipt-warnings-badge="true"
                      style={{
                        color: "var(--nw-amber)",
                      }}
                    >
                      {receipt.warnings.length} {receipt.warnings.length === 1 ? "warning" : "warnings"}
                    </span>
                  ) : null}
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
                    {receipt.isolation.limit_exceeded
                      ? ` · limit exceeded: ${receipt.isolation.limit_exceeded}`
                      : ""}
                  </dd>
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Safe Args</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                    {receipt.safe_input_summary}
                  </dd>
                  {receipt.outcome_summary ? (
                    <>
                      <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Outcome</dt>
                      <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                        {receipt.outcome_summary}
                      </dd>
                    </>
                  ) : null}
                  <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Digest</dt>
                  <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                    {receipt.canonical_args_digest}
                  </dd>
                  {costDisplay ? (
                    <>
                      <dt style={{ color: "var(--nw-dim)", textTransform: "uppercase" }}>Cost</dt>
                      <dd style={{ margin: 0, color: "var(--nw-bone-2)" }}>{costDisplay}</dd>
                    </>
                  ) : null}
                  {receipt.post_revocation_redacted ? (
                    <>
                      <dt style={{ color: "var(--nw-amber)", textTransform: "uppercase" }}>Redaction</dt>
                      <dd style={{ margin: 0, color: "var(--nw-amber)", overflowWrap: "anywhere" }}>
                        Details redacted after evidence revocation
                      </dd>
                    </>
                  ) : null}
                  {receipt.warnings.length > 0 ? (
                    <>
                      <dt style={{ color: "var(--nw-amber)", textTransform: "uppercase" }}>Warnings</dt>
                      <dd style={{ margin: 0, color: "var(--nw-bone-2)", overflowWrap: "anywhere" }}>
                        {receipt.warnings.join(" · ")}
                      </dd>
                    </>
                  ) : null}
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
        : undefined) ?? (brief.status === "current" ? defaultVerdict : null);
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
            {item.author.kind === "bot" ? (
              <BotAvatar
                principalId={item.author.principal_id}
                displayName={item.author.display_name}
                characterId={botAvatarByPrincipalId?.[item.author.principal_id]}
                size={24}
              />
            ) : (
              <span style={{ ...SIGIL_STYLE, borderColor: "var(--nw-hairline-amber)", color: "var(--nw-amber)" }} aria-hidden="true">
                {authorSigilText(item.author)}
              </span>
            )}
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
                  style={EVIDENCE_BUTTON_STYLE}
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
    options?: {
      readonly insideCollapsedThread?: boolean;
      readonly immediateRootId?: string;
    },
  ) => {
    const isHuman = isHumanMessageRow(item);
    const isDissent = Boolean(item.dissent || item.stance === "challenges");
    const headingId = `thread-item-${item.contribution_id}`;
    const isHighlighted = highlightedContributionId === item.contribution_id;
    const immediateRootId = options?.immediateRootId;
    const hideImmediateParentRef =
      Boolean(immediateRootId) &&
      item.kind === "dispatch" &&
      item.parent_contribution_id === immediateRootId &&
      visibleById.has(immediateRootId!);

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
          className="tq-chat-row tq-chat-row--human"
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
          <span style={SIGIL_STYLE} aria-hidden="true">
            {authorSigilText(item.author)}
          </span>
          <div style={CHAT_ROW_CONTENT_STYLE}>
            {renderParentReference(item)}
            <div
              style={{
                display: "flex",
                flexWrap: "nowrap",
                alignItems: "flex-start",
                justifyContent: "space-between",
                gap: "8px",
              }}
            >
              <div style={{ display: "flex", alignItems: "baseline", gap: "7px", flexWrap: "wrap", minWidth: 0, flex: "1 1 auto" }}>
                <span
                  id={headingId}
                  style={{ fontWeight: 600, fontSize: "var(--nw-size-ui-base)", color: "var(--nw-bone)" }}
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
                  className="tq-chat-reply-btn"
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
                fontSize: "var(--nw-size-ui-base)",
                lineHeight: 1.55,
                color: "var(--nw-bone-2)",
                whiteSpace: "pre-wrap",
                overflowWrap: "anywhere",
              }}
            >
              {renderFormattedText(item.body)}
            </p>
          </div>
        </article>
      );
    }

    const baseCardStyle = isDissent ? DISSENT_CARD_STYLE : DISPATCH_CARD_STYLE;
    const showCustomHeading = !isGenericAutoTitle(item.title, item.author.display_name);

    return (
      <article
        ref={registerItemRef(item.contribution_id)}
        tabIndex={0}
        aria-labelledby={headingId}
        className={`tq-chat-row tq-chat-row--bot${isDissent ? " tq-chat-row--dissent" : ""}`}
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
        {item.author.kind === "bot" ? (
          <BotAvatar
            principalId={item.author.principal_id}
            displayName={item.author.display_name}
            characterId={botAvatarByPrincipalId?.[item.author.principal_id]}
            size={36}
            style={
              isDissent
                ? { borderColor: "var(--nw-dissent-border, var(--nw-dissent-red, #F07A64))" }
                : undefined
            }
          />
        ) : (
          <span
            style={
              isDissent
                ? {
                    ...SIGIL_STYLE,
                    color: "var(--nw-dissent-red)",
                    borderColor: "var(--nw-dissent-border, var(--nw-dissent-red, #F07A64))",
                  }
                : SIGIL_STYLE
            }
            aria-hidden="true"
          >
            {authorSigilText(item.author)}
          </span>
        )}

        <div style={CHAT_ROW_CONTENT_STYLE}>
          {hideImmediateParentRef ? null : renderParentReference(item)}
          <div
            style={{
              display: "flex",
              flexWrap: "nowrap",
              alignItems: "flex-start",
              justifyContent: "space-between",
              gap: "8px",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: "7px", flexWrap: "wrap", minWidth: 0, flex: "1 1 auto" }}>
              <span
                id={showCustomHeading ? undefined : headingId}
                style={{
                  fontWeight: 600,
                  color: "var(--nw-bone)",
                  fontSize: "var(--nw-size-ui-base)",
                }}
              >
                {item.author.display_name}
              </span>
              {item.author.kind === "bot" ? (
                <span style={CHAT_BOT_TAG_STYLE}>
                  {item.kind === "synthesis" ? "SYNTHESIS" : "BOT"}
                </span>
              ) : null}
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
                  color: "var(--nw-micro)",
                }}
              >
                {formatUtcTimestamp(item.created_at)}
              </span>
            </div>

            {onReply ? (
              <button
                type="button"
                className="tq-chat-reply-btn"
                style={ACTION_BUTTON_STYLE}
                onClick={() => onReply(item)}
              >
                Reply
              </button>
            ) : null}
          </div>

          {showCustomHeading ? (
            <h3
              id={headingId}
              style={{
                margin: "2px 0 0",
                fontFamily: "var(--nw-font-editorial)",
                fontSize: "var(--nw-size-dispatch-head)",
                color: "var(--nw-bone)",
              }}
            >
              {item.title}
            </h3>
          ) : null}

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
              fontFamily: "var(--nw-font-ui)",
              fontSize: "var(--nw-size-ui-base)",
              lineHeight: 1.55,
              color: "var(--nw-bone-2)",
              whiteSpace: "pre-wrap",
              overflowWrap: "anywhere",
            }}
          >
            {renderFormattedText(item.body)}
          </p>

          {renderInlineApprovalsAndDisclosures(item)}
          {renderInlineReceipts(item)}

          {item.evidence_ids.length > 0 ? (
            <div style={{ display: "flex", flexWrap: "wrap", gap: "6px", marginTop: "4px" }}>
              {item.evidence_ids.map((evidenceId) =>
                onSelectEvidence ? (
                  <button
                    key={evidenceId}
                    type="button"
                    style={EVIDENCE_BUTTON_STYLE}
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
              maxHandoffHops={
                item.turn_id ? (turnById.get(item.turn_id)?.budget_usage.max_handoff_hops ?? null) : null
              }
              idPrefix={`contrib-${item.contribution_id}`}
              participantsById={participantsById}
              onSelectMessage={focusContribution}
              onSelectResult={focusContribution}
            />
          ) : null}
        </div>
      </article>
    );
  };

  const renderTurnBar = (turn: TurnActivityData, triggerContribution: ThreadContribution) => {
    const tuckedItems = tuckedByTurnId.get(turn.turn_id) ?? [];
    const displayFilterActive = filterSet.size > 0;
    const visibleTuckedItems = displayFilterActive
      ? tuckedItems.filter((entry) => filterSet.has(entry.author.principal_id))
      : tuckedItems;
    const isSingleBotDirectTurn =
      !isDeskPrompt(triggerContribution) &&
      turn.planned_bot_principal_ids.length <= 1 &&
      turn.runs.length <= 1 &&
      turn.handoffs.length === 0 &&
      tuckedItems.length === 0;
    const isCollapsible =
      !isSingleBotDirectTurn &&
      (Boolean(turn.thread_summary) || tuckedItems.length > 0 || isDeskPrompt(triggerContribution));

    if (!isCollapsible) {
      // Slack / Discord / Telegram feel: once a direct 1-on-1 bot reply has landed
      // cleanly with zero missing voices or handoffs, hide the completed turn chrome
      // so the conversation reads naturally from message to reply.
      const hasPublishedInlineReply =
        turn.runs.some(
          (run) => Boolean(run.contribution_id) && visibleById.has(run.contribution_id!),
        ) ||
        contributions.some(
          (c) =>
            c.turn_id === turn.turn_id &&
            c.contribution_id !== triggerContribution.contribution_id &&
            visibleById.has(c.contribution_id),
        );
      if (
        isSingleBotDirectTurn &&
        turn.status === "complete" &&
        turn.missing_contributions.length === 0 &&
        hasPublishedInlineReply
      ) {
        return null;
      }

      return (
        <TurnActivityBar
          key={turn.turn_id}
          turn={turn}
          compactChat={isSingleBotDirectTurn}
          botAvatarByPrincipalId={botAvatarByPrincipalId}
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

    // F04: Build attachedHandoffIds from UNFILTERED tuckedItems so hidden dispatches'
    // handoffs are never promoted to standalone, and filter standalone handoffs by filterSet.
    const attachedHandoffIds = new Set<string>();
    for (const entry of tuckedItems) {
      if (entry.handoff) {
        attachedHandoffIds.add(entry.handoff.handoff_id);
      }
    }
    const standaloneHandoffs = turn.handoffs.filter((handoff) => {
      if (attachedHandoffIds.has(handoff.handoff_id)) {
        return false;
      }
      if (!displayFilterActive) {
        return true;
      }
      return (
        filterSet.has(handoff.requester_principal_id) ||
        filterSet.has(handoff.target_principal_id)
      );
    });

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

    const visibleAttachedHandoffCount = visibleTuckedItems.filter((entry) =>
      Boolean(entry.handoff),
    ).length;
    const threadHandoffCount = standaloneHandoffs.length + visibleAttachedHandoffCount;
    const threadDissentCount = visibleTuckedItems.filter((entry) =>
      Boolean(entry.dissent || entry.stance === "challenges"),
    ).length;

    const isExpanded = Object.hasOwn(turnExpansionOverrides, turn.turn_id)
      ? Boolean(turnExpansionOverrides[turn.turn_id])
      : turn.thread_summary?.default_collapsed === false;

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
        expanded={isExpanded}
        onToggleExpand={
          onToggleTurnExpand ? (turnId) => onToggleTurnExpand(turnId, isExpanded) : undefined
        }
        threadContent={threadContent}
        threadReplyCount={visibleTuckedItems.length}
        threadHandoffCount={threadHandoffCount}
        threadDissentCount={threadDissentCount}
        displayFilterActive={displayFilterActive}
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
                  style={
                    visibleReplies.length === 1 &&
                    visibleReplies[0]!.kind === "dispatch" &&
                    visibleReplies[0]!.parent_contribution_id === group.root.contribution_id
                      ? FLUSH_REPLY_LIST_STYLE
                      : REPLY_LIST_STYLE
                  }
                  aria-label={`Replies to ${group.root.author.display_name}`}
                  data-reply-list-level="1"
                >
                  {visibleReplies.map((reply) => {
                    const replyTurns = turnsByTriggerId.get(reply.contribution_id) ?? [];
                    return (
                      <li
                        key={reply.contribution_id}
                        style={{ display: "flex", flexDirection: "column", gap: "4px" }}
                      >
                        {renderContributionItem(reply, 1, {
                          immediateRootId: group.root.contribution_id,
                        })}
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
  const handledFocusRequestIdRef = useRef<number>(0);
  const pendingFocusContributionIdRef = useRef<string | null>(null);
  // D001 + F09: Manual expand/collapse overrides keyed by turn_id; defaults follow server default_collapsed.
  const [turnExpansionOverrides, setTurnExpansionOverrides] = useState<
    Readonly<Record<string, boolean>>
  >({});
  const [expandedReceiptIds, setExpandedReceiptIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );

  const handleToggleTurnExpand = (turnId: string, currentlyExpanded: boolean) => {
    setTurnExpansionOverrides((prev) => ({
      ...prev,
      [turnId]: !currentlyExpanded,
    }));
  };

  const handleToggleReceiptExpand = (receiptKey: string) => {
    setExpandedReceiptIds((prev) => {
      const next = new Set(prev);
      if (next.has(receiptKey)) {
        next.delete(receiptKey);
      } else {
        next.add(receiptKey);
      }
      return next;
    });
  };

  const handleItemElement = (contributionId: string) => (element: HTMLElement | null) => {
    if (element) {
      itemRefs.current.set(contributionId, element);
      if (pendingFocusContributionIdRef.current === contributionId) {
        pendingFocusContributionIdRef.current = null;
        scrollAndFocusElement(element);
      }
    } else {
      itemRefs.current.delete(contributionId);
    }
  };

  // F07: Focus mounted contributions immediately, or auto-expand their collapsed turn and focus on mount.
  const handleFocusContribution = (contributionId: string) => {
    const mounted = itemRefs.current.get(contributionId);
    if (mounted) {
      pendingFocusContributionIdRef.current = null;
      scrollAndFocusElement(mounted);
      return;
    }
    const { tuckedTurnIdByContributionId } = partitionCollapsedThreadContributions(
      props.contributions,
      props.turns ?? [],
      props.historyVisibleFromSeq ?? 0,
    );
    const owningTurnId = tuckedTurnIdByContributionId.get(contributionId);
    if (owningTurnId) {
      pendingFocusContributionIdRef.current = contributionId;
      setTurnExpansionOverrides((prev) =>
        prev[owningTurnId] === true ? prev : { ...prev, [owningTurnId]: true },
      );
    }
  };

  useEffect(() => {
    const request = props.focusRequest;
    if (!request || request.requestId === handledFocusRequestIdRef.current) {
      return;
    }
    handledFocusRequestIdRef.current = request.requestId;
    handleFocusContribution(request.contributionId);
  }, [props.contributions, props.focusRequest, props.historyVisibleFromSeq, props.turns]);

  const handleItemKeyDown =
    (contributionId: string, orderedIds: readonly string[]) =>
    (event: KeyboardEvent<HTMLElement>) => {
      // F01: Never hijack ArrowUp/ArrowDown inside nested interactive or editable inputs.
      if (event.target !== event.currentTarget || isEditableElement(event.target)) {
        return;
      }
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
    };

  return (
    <MessageThreadListView
      {...props}
      turnExpansionOverrides={turnExpansionOverrides}
      expandedReceiptIds={expandedReceiptIds}
      onToggleTurnExpand={handleToggleTurnExpand}
      onToggleReceiptExpand={handleToggleReceiptExpand}
      onItemElement={handleItemElement}
      onFocusContribution={handleFocusContribution}
      onItemKeyDown={handleItemKeyDown}
    />
  );
}
