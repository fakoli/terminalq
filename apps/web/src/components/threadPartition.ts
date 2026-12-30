export interface PartitionableContribution {
  readonly contribution_id: string;
  readonly order: number;
  readonly kind: "message" | "dispatch" | "synthesis";
  readonly created_at: string;
  readonly root_contribution_id?: string | null;
  readonly parent_contribution_id?: string | null;
  readonly turn_id?: string | null;
  readonly in_collapsed_thread?: boolean;
  readonly linked_briefing_artifact_id?: string | null;
}

export interface PartitionableTurn {
  readonly turn_id: string;
  readonly trigger_contribution_id: string;
  readonly coordinator_synthesis_contribution_id?: string | null;
  readonly thread_summary?: {
    readonly synthesis_contribution_id?: string | null;
    readonly dispatch_contribution_ids: readonly string[];
  };
}

export interface PartitionedThreadStream<
  TContribution extends PartitionableContribution,
  TTurn extends PartitionableTurn,
> {
  readonly visibleById: ReadonlyMap<string, TContribution>;
  readonly turnById: ReadonlyMap<string, TTurn>;
  readonly turnsByTriggerId: ReadonlyMap<string, readonly TTurn[]>;
  readonly tuckedByTurnId: ReadonlyMap<string, readonly TContribution[]>;
  readonly tuckedTurnIdByContributionId: ReadonlyMap<string, string>;
  readonly tuckedContributionIds: ReadonlySet<string>;
  readonly mainContributions: readonly TContribution[];
}

export function compareContributionOrder<TContribution extends PartitionableContribution>(
  a: TContribution,
  b: TContribution,
): number {
  if (a.order !== b.order) {
    return a.order - b.order;
  }
  if (a.created_at !== b.created_at) {
    return a.created_at.localeCompare(b.created_at);
  }
  return a.contribution_id.localeCompare(b.contribution_id);
}

export function isSynthesisOrBriefItem<
  TContribution extends PartitionableContribution,
  TTurn extends PartitionableTurn,
>(contribution: TContribution, turn?: TTurn): boolean {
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

/**
 * Classifies visible contributions into main-stream items vs. specialist dispatches tucked
 * inside Slack-style collapsed turn threads (`D001`). Synthesis/Brief cards and direct
 * 1-on-1 replies ALWAYS remain inline in main chat.
 */
export function partitionCollapsedThreadContributions<
  TContribution extends PartitionableContribution,
  TTurn extends PartitionableTurn,
>(
  contributions: readonly TContribution[],
  turns: readonly TTurn[],
  historyVisibleFromSeq = 0,
): PartitionedThreadStream<TContribution, TTurn> {
  const visibleById = new Map<string, TContribution>();
  for (const item of contributions) {
    if (item.order >= historyVisibleFromSeq) {
      visibleById.set(item.contribution_id, item);
    }
  }

  const turnsByTriggerId = new Map<string, TTurn[]>();
  const turnById = new Map<string, TTurn>();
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

  const sorted = [...visibleById.values()].sort(compareContributionOrder);
  const tuckedByTurnId = new Map<string, TContribution[]>();
  const tuckedTurnIdByContributionId = new Map<string, string>();
  const tuckedContributionIds = new Set<string>();
  const mainContributions: TContribution[] = [];

  for (const item of sorted) {
    const summaryTurnId = dispatchIdToTurnId.get(item.contribution_id);
    const directTurn = item.turn_id ? turnById.get(item.turn_id) : undefined;
    const summaryTurn = summaryTurnId ? turnById.get(summaryTurnId) : undefined;
    const associatedTurn = summaryTurn ?? directTurn;

    if (item.kind === "message" || isSynthesisOrBriefItem(item, associatedTurn)) {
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
      tuckedTurnIdByContributionId.set(item.contribution_id, resolvedTuckTurnId);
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
    tuckedTurnIdByContributionId,
    tuckedContributionIds,
    mainContributions,
  };
}
