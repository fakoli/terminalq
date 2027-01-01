// Operator-only live journey. This module is never included in the browser bundle or CI.
import { chromium } from "@playwright/test";
import { readFileSync } from "node:fs";
import { DeskError, requireResult, runScenario } from "./research-room.mjs";

async function openDesk(browser, handoff) {
  const context = await browser.newContext({ serviceWorkers: "block" });
  const launcher = await context.newPage();
  const [page] = await Promise.all([
    context.waitForEvent("page", { timeout: 10000 }),
    launcher.goto(handoff),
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

async function main() {
  const input = JSON.parse(readFileSync(0, "utf8"));
  const browser = await chromium.launch();
  try {
    const api = await openDesk(browser, input.handoff);
    // Only clear tools in the freshly provisioned, isolated workspace.
    const analysts = new Set(input.scenarios.flatMap(s => s.questions.map(([bot]) => bot)));
    for (const bot of analysts) {
      await api("bots/bot_" + bot + "/loadout", {
        internet_enabled: false, mcp_ids: [], tool_ids: [], plugin_ids: [], skill_ids: [],
      }, "PUT");
    }
    for (const scenario of input.scenarios) console.log(JSON.stringify(await runScenario(api, scenario)));
  } finally { await browser.close(); }
}
main().catch(error => {
  console.error(error instanceof DeskError ? error.message : "Could not complete the local browser journey.");
  process.exitCode = 1;
});
