import type { ContractSchemas } from "./api/client";

export const CANCELLABLE_TASK_LABELS: ReadonlyMap<ContractSchemas["RuntimeBotRunStatus"], string> = new Map([
  ["queued", "Queued"],
  ["running", "Running"],
  ["awaiting_approval", "Awaiting approval"],
]);

// The action and its confirmation must use the same order and eligibility.
export function cancellableBotTasks<Run extends Pick<ContractSchemas["RuntimeBotRun"], "bot_id" | "status">>(
  runs: readonly Run[],
  botId: string,
) {
  return runs.filter(run => run.bot_id === botId && CANCELLABLE_TASK_LABELS.has(run.status));
}
