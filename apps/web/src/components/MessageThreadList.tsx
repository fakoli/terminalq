import { useCallback, useRef } from "react";
import type { CSSProperties, KeyboardEvent, KeyboardEventHandler } from "react";

import {
  HandoffCard,
  type HandoffCardData,
  type HandoffPrincipalSummary,
} from "./HandoffCard";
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
  readonly turn_id?: string | null;
  readonly bot_run_id?: string | null;
  readonly handoff?: HandoffCardData;
}

export interface MessageThreadListProps {
  readonly contributions: readonly ThreadContribution[];
  readonly turns?: readonly TurnActivityData[];
  readonly parentSummariesById?: Readonly<Record<string, ThreadParentSummary>>;
  readonly participantsById?: Readonly<Record<string, HandoffPrincipalSummary>>;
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
}

interface ThreadGroup {
  readonly root: ThreadContribution;
  readonly replies: readonly ThreadContribution[];
}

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
  gap: "4px",
  padding: "8px 12px",
  backgroundColor: "var(--nw-rail-bg)",
  border: "1px solid var(--nw-hairline)",
  borderLeft: "2px solid var(--nw-dim-strong)",
};

const DISPATCH_CARD_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "8px",
  padding: "var(--nw-space-md)",
  backgroundColor: "var(--nw-card-bg)",
  border: "1px solid var(--nw-hairline)",
  borderLeft: "3px solid var(--nw-amber)",
};

const DISSENT_CARD_STYLE: CSSProperties = {
  ...DISPATCH_CARD_STYLE,
  borderLeft: "3px solid var(--nw-dissent-red)",
  backgroundColor: "var(--nw-dissent-card-tint)",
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
  padding: "2px 8px",
  fontFamily: "var(--nw-font-mono)",
  fontSize: "var(--nw-size-label)",
  textTransform: "uppercase",
  letterSpacing: "0.06em",
  cursor: "pointer",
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

function truncateExcerpt(text: string, maxLength = 96): string {
  const trimmed = text.trim();
  if (trimmed.length <= maxLength) {
    return trimmed;
  }
  return `${trimmed.slice(0, maxLength - 1)}…`;
}

export interface MessageThreadListViewProps extends MessageThreadListProps {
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
  historyVisibleFromSeq = 0,
  filterPrincipalIds = [],
  canCancelTurns = true,
  cancellingTurnId = null,
  cancellingRunIds,
  onReply,
  onSelectEvidence,
  onStopBranch,
  onCancelTurn,
  onItemElement,
  onFocusContribution,
  onItemKeyDown,
}: MessageThreadListViewProps) {
  const visibleById = new Map<string, ThreadContribution>();
  for (const item of contributions) {
    if (item.order >= historyVisibleFromSeq) {
      visibleById.set(item.contribution_id, item);
    }
  }

  const turnsByTriggerId = new Map<string, TurnActivityData[]>();
  for (const turn of turns) {
    const existing = turnsByTriggerId.get(turn.trigger_contribution_id) ?? [];
    existing.push(turn);
    turnsByTriggerId.set(turn.trigger_contribution_id, existing);
  }

  const turnById = new Map<string, TurnActivityData>();
  for (const turn of turns) {
    turnById.set(turn.turn_id, turn);
  }

  const filterSet = new Set(filterPrincipalIds);

  // Group contributions into one-level threads:
  // Level 0 = root contribution; Level 1 = all replies & bot dispatches sharing root/trigger,
  // sorted strictly in filing order (never nested more than 1 visible level).
  const sorted = [...visibleById.values()].sort(compareFilingOrder);
  const roots: ThreadContribution[] = [];
  const repliesByRoot = new Map<string, ThreadContribution[]>();

  for (const item of sorted) {
    const linkedTurn = item.turn_id ? turnById.get(item.turn_id) : undefined;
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
      visibleById.has(candidateRootId);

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

  const filteredGroups = threadGroups
    .map((group) => {
      const visibleReplies =
        filterSet.size === 0
          ? group.replies
          : group.replies.filter((reply) => filterSet.has(reply.author.principal_id));
      const showRoot =
        filterSet.size === 0 ||
        filterSet.has(group.root.author.principal_id) ||
        visibleReplies.length > 0;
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

    const summary = Object.hasOwn(parentSummariesById, parentId)
      ? parentSummariesById[parentId]
      : undefined;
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

  const renderContributionItem = (item: ThreadContribution, level: 0 | 1) => {
    const isHuman = isHumanMessageRow(item);
    const isDissent = Boolean(item.dissent || item.stance === "challenges");
    const headingId = `thread-item-${item.contribution_id}`;

    if (isHuman) {
      return (
        <article
          ref={registerItemRef(item.contribution_id)}
          tabIndex={0}
          aria-labelledby={headingId}
          data-contribution-id={item.contribution_id}
          data-row-kind="human-message"
          data-reply-level={level}
          style={HUMAN_ROW_STYLE}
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
            <div style={{ display: "flex", alignItems: "baseline", gap: "8px", flexWrap: "wrap" }}>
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
            {item.body}
          </p>
        </article>
      );
    }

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
        style={isDissent ? DISSENT_CARD_STYLE : DISPATCH_CARD_STYLE}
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
          {item.body}
        </p>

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

              {linkedTurns.map((turn) => (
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
              ))}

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
                        {replyTurns.map((turn) => (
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
                        ))}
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
      onItemElement={handleItemElement}
      onFocusContribution={handleFocusContribution}
      onItemKeyDown={handleItemKeyDown}
    />
  );
}
