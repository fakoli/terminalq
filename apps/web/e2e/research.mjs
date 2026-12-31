// Operator-only live journey. This module is never included in the browser bundle or CI.
import { chromium } from "@playwright/test";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

class DeskError extends Error {}

function requireResult(condition, message) {
  if (!condition) throw new DeskError(message);
}

async function openDesk(browser, handoff) {
  const context = await browser.newContext({ serviceWorkers: "block" });
  const launcher = await context.newPage();
  const [page] = await Promise.all([
    context.waitForEvent("page", { timeout: 10000 }),
    launcher.goto(pathToFileURL(handoff).href),
  ]);
  await page.waitForURL(/^http:\/\/127\.0\.0\.1:\d+\/$/, { timeout: 10000 });
  const origin = new URL(page.url()).origin;
  await page.getByTestId("rail-new-room-button").or(page.getByTestId("open-create-room-button")).first().waitFor({ timeout: 15000 });
  async function api(path, data, method = data ? "POST" : "GET") {
    const response = await context.request.fetch(origin + "/api/v1/" + path, {
      method, headers: { Origin: origin }, data, maxRedirects: 0, timeout: 15000,
    });
    try {
      requireResult(response.ok(), method + " " + path.split("/")[0] + " returned " + response.status());
      return await response.json();
    } finally { await response.dispose(); }
  }
  const health = await api("health");
  requireResult(health.mode === "live" && health.status === "ok" && !health.synthetic, "Live desk unavailable");
  return api;
}

async function addBot(api, room, bot) {
  const path = "bots/bot_" + bot + "/loadout";
  const detail = await api(path, {
    internet_enabled: false, mcp_ids: [], tool_ids: [], plugin_ids: [], skill_ids: [],
  }, "PUT");
  requireResult(!detail.loadout.internet_enabled && !detail.effective_mcp_ids.length &&
    detail.model_id === "llm.primary" && detail.principal_id === "prn_" + bot + "_bot",
    "Unexpected model or bot settings");
  const invitation = await api(room + "/invitations", {
    invitee_principal_id: detail.principal_id, invitee_kind: "bot", room_role: "member",
    history_mode: "future_only", confirm_bot_disclosure: true,
    expected_roster_revision: (await api(room)).policy.roster_revision, idempotency_key: randomUUID(),
  });
  await api("invitations/" + invitation.invitation_id + "/accept", {
    confirm_role_and_boundary: true, invitation_code: invitation.invitation_code, idempotency_key: randomUUID(),
  });
  return detail.principal_id;
}

async function ask(api, room, principal, body) {
  const { policy } = await api(room);
  const { turn, contribution } = await api(room + "/messages", {
    body, addressing: { mode: "explicit_selection", selected_principal_ids: [principal] },
    expected_roster_revision: policy.roster_revision, expected_policy_revision: policy.policy_revision,
    idempotency_key: randomUUID(),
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

async function runScenario(api, { title, evidence, questions }) {
  const result = await api("rooms", { title, profile: "general", room_kind: "persistent", idempotency_key: randomUUID() });
  const room = "rooms/" + result.room.room_id;
  const analysts = new Map();
  for (const [bot] of questions) analysts.set(bot, await addBot(api, room, bot));
  const replies = [];
  for (const [bot, prompt] of questions) {
    const question = prompt + " Use only the evidence and prior replies here. Give two concise sentences. No extra figures or investment advice.";
    console.error(title + " · " + bot);
    replies.push(await ask(api, room, analysts.get(bot), replies.length ? question : question + "\n\n" + evidence));
  }
  console.log(JSON.stringify({ title, room: result.room.room_id, evidence, replies }));
}

async function main() {
  const input = JSON.parse(readFileSync(0, "utf8"));
  const browser = await chromium.launch();
  try {
    const api = await openDesk(browser, input.handoff);
    for (const scenario of input.scenarios) await runScenario(api, scenario);
  } finally { await browser.close(); }
}
main().catch(error => {
  console.error(error instanceof DeskError ? error.message : "Could not complete the local browser journey.");
  process.exitCode = 1;
});
