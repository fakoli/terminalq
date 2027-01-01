// Run a three-analyst journey through an already authenticated TerminalQ API.
import { setTimeout as delay } from "node:timers/promises";

export class DeskError extends Error {}

export function requireResult(condition, message) {
  if (!condition) throw new DeskError(message);
}

async function addBot(api, room, bot) {
  const detail = await api("bots/bot_" + bot + "/loadout");
  const { loadout } = detail;
  const empty = ids => Array.isArray(ids) && ids.length === 0;
  requireResult(loadout.internet_enabled === false &&
    [loadout.tool_ids, loadout.plugin_ids, loadout.skill_ids, loadout.mcp_ids,
      detail.effective_tool_ids, detail.effective_mcp_ids, detail.effective_skill_ids].every(empty) &&
    detail.model_id === "llm.primary" && detail.principal_id === "prn_" + bot + "_bot",
    "Unexpected model or bot settings");
  const invitation = await api(room + "/invitations", {
    invitee_principal_id: detail.principal_id, invitee_kind: "bot", room_role: "member",
    history_mode: "future_only", confirm_bot_disclosure: true,
    expected_roster_revision: (await api(room)).policy.roster_revision, idempotency_key: crypto.randomUUID(),
  });
  await api("invitations/" + invitation.invitation_id + "/accept", {
    confirm_role_and_boundary: true, invitation_code: invitation.invitation_code, idempotency_key: crypto.randomUUID(),
  });
  return detail.principal_id;
}

async function ask(api, room, principal, body) {
  const { policy } = await api(room);
  const { turn, contribution } = await api(room + "/messages", {
    body, addressing: { mode: "explicit_selection", selected_principal_ids: [principal] },
    expected_roster_revision: policy.roster_revision, expected_policy_revision: policy.policy_revision,
    idempotency_key: crypto.randomUUID(),
  });
  requireResult(turn?.planned_bot_principal_ids.length === 1 && turn.planned_bot_principal_ids[0] === principal,
    "The requested analyst was not selected");
  const deadline = Date.now() + 120000;
  while (Date.now() < deadline) {
    const saved = await api(room + "/turns/" + turn.turn_id);
    if (["queued", "running"].includes(saved.status)) { await delay(500); continue; }
    const [run] = saved.runs;
    requireResult(saved.status === "complete" && saved.trigger_contribution_id === contribution.contribution_id &&
      saved.runs.length === 1 && run.status === "completed" && run.bot_principal_id === principal &&
      run.contribution_id && run.tool_calls_used === 0, "Incomplete or unexpected run (" + saved.status + ")");
    const messages = (await api(room + "/messages")).items;
    const answer = messages.find(item => item.contribution_id === run.contribution_id);
    requireResult(answer?.author.principal_id === principal && answer.status === "filed" && answer.body.trim() &&
      messages.some(item => item.contribution_id === contribution.contribution_id && item.body === body),
      "No matching saved question and answer");
    return { analyst: run.bot_display_name, turn: saved.turn_id, run: run.run_id, contribution: run.contribution_id,
      completed: run.completed_at, reply: answer.body };
  }
  throw new DeskError("Turn timed out");
}

export async function runScenario(api, { title, evidence, questions }) {
  const result = await api("rooms", { title, profile: "general", room_kind: "persistent", idempotency_key: crypto.randomUUID() });
  const room = "rooms/" + result.room.room_id;
  const analysts = new Map();
  for (const [bot] of questions) analysts.set(bot, await addBot(api, room, bot));
  const replies = [];
  for (const [bot, prompt] of questions) {
    const question = prompt + " Use only the evidence and prior replies here. Give two concise sentences. No extra figures or investment advice.";
    console.error(title + " · " + bot);
    replies.push(await ask(api, room, analysts.get(bot), replies.length ? question : question + "\n\n" + evidence));
  }
  return { title, room: result.room.room_id, evidence, replies };
}
