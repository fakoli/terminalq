import {
  SEED_ROOM_ID,
  authenticateViaHandoff,
  expect,
  seedNightWireRoomAndSelect,
  test,
} from "./fixtures";

test.describe("TerminalQ real synthetic backend journeys", () => {
  test("completes auth handoff, empty, happy, loading, degraded, failed, and recovery journeys against the real synthetic backend", async ({
    browser,
    backend,
    restartedBackend,
  }) => {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    try {
      // 1. Unauthorized journey: unauthenticated browser request fails closed with real 401.
      const unauthPage = await context.newPage();
      await unauthPage.goto(`${backend.origin}/`);
      const unauthMain = unauthPage.locator("main#night-wire-main");
      await expect(unauthMain).toHaveAttribute("data-room-state", "unauthorized");
      await expect(
        unauthPage.getByRole("heading", { name: "Session authorization required" }),
      ).toBeVisible();
      await expect(unauthPage.getByText("Sign in to reopen your saved room.")).toBeVisible();
      await unauthPage.close();

      // 2. Bootstrap cookie exchange via real launcher handoff (file:// -> postMessage -> Set-Cookie).
      const page = await authenticateViaHandoff(context, backend);

      // Consume the restarted backend's one-time bootstrap handoff immediately while its 60s
      // BOOTSTRAP_LIFETIME window is fresh, verifying durable restart recovery across SQLite.
      const restartedContext = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      try {
        const reopenedPage = await authenticateViaHandoff(restartedContext, restartedBackend);
        const reopenedMain = reopenedPage.locator("main#night-wire-main");
        await expect(reopenedMain).toHaveAttribute("data-room-state", "ready");
        await expect(reopenedMain).toHaveAttribute("data-room-id", SEED_ROOM_ID);
        await expect(reopenedPage.getByRole("heading", { name: "Saved briefing" })).toBeVisible();
        await expect(reopenedPage.locator("article.nw-dispatch-card").first()).toBeVisible();
      } finally {
        await restartedContext.close();
      }

      // Consumed one-time bootstrap secret must be rejected on replay with HTTP 401.
      const replayResponse = await context.request.post(`${backend.origin}/api/v1/session/bootstrap`, {
        headers: {
          Origin: backend.origin,
          "Content-Type": "application/json",
        },
        data: { secret: backend.bootstrapSecret },
      });
      expect(replayResponse.status()).toBe(401);

      // 3. Default private room entry: fresh isolated synthetic home automatically opens the
      //    user's private Night Wire room with a visible left chat/rooms list and + NEW control.
      const main = page.locator("main#night-wire-main");
      await expect(page.getByRole("tab", { name: /^Rooms 1$/ })).toHaveAttribute(
        "aria-selected",
        "true",
      );
      const activeRoomCard = page.locator(`button[data-room-id="${SEED_ROOM_ID}"]`);
      await expect(activeRoomCard).toBeVisible();
      await expect(activeRoomCard).toHaveAttribute("aria-current", "page");
      await expect(page.getByTestId("rail-new-room-button")).toBeVisible();
      await expect(page.getByTestId("masthead-privacy-button")).toBeVisible();
      await expect(page.getByText("No saved room is selected.")).toHaveCount(0);

      // A launcher owner receives room discoveries from another client, too.
      const created = await context.request.post(`${backend.origin}/api/v1/rooms`, {
        headers: { Origin: backend.origin },
        data: { title: "Research in another window", profile: "general", room_kind: "persistent", idempotency_key: crypto.randomUUID() },
      });
      expect(created.status()).toBe(201);
      await expect(page.getByRole("button", { name: /Research in another window/ })).toBeVisible();
      await expect(activeRoomCard).toHaveAttribute("aria-current", "page");

      // 4. Seed the scripted Night Wire room and persist last-selected room preference in SQLite.
      await seedNightWireRoomAndSelect(context, backend.origin, "e2e-night-wire-starter-1");

      // Observe real static asset responses (CSS + self-hosted .woff2 fonts) during reload.
      const stylesheetStatuses: number[] = [];
      const fontResponses: Array<{ url: string; status: number }> = [];
      const onResponse = (response: { url(): string; status(): number }) => {
        const url = response.url();
        if (url.endsWith("/assets/index.css")) {
          stylesheetStatuses.push(response.status());
        } else if (url.includes("/fonts/") && url.endsWith(".woff2")) {
          fontResponses.push({ url, status: response.status() });
        }
      };
      page.on("response", onResponse);

      await page.reload({ waitUntil: "load" });

      // 5. Happy journey: Night Wire room reopens automatically with full server-provided state.
      await expect(main).toHaveAttribute("data-room-state", "ready");
      await expect(main).toHaveAttribute("data-room-id", SEED_ROOM_ID);
      await expect(page.locator(".nw-mode-badge")).toHaveText("Synthetic demo");
      await page.getByText("Session details").click();
      await expect(page.locator(".nw-session-value")).toContainText(SEED_ROOM_ID);
      await expect(page.locator(".nw-wire-thread-id")).toContainText("Revision");
      await page.getByText("Session details").click();
      await expect(
        page.getByRole("heading", { name: "Night Wire", exact: true }),
      ).toBeVisible();
      await expect(page.getByRole("heading", { name: "Saved briefing" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Dispatches filed" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Evidence" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Mandate" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Portfolio" })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Ledger" })).toBeVisible();

      const dispatchCards = page.locator("article.nw-dispatch-card");
      const totalDispatches = await dispatchCards.count();
      expect(totalDispatches).toBeGreaterThanOrEqual(1);
      await expect(page.locator(".nw-dissent-line").first()).toBeVisible();
      await expect(page.locator(".nw-evidence-item").first()).toBeVisible();

      // Room-list events keep a fetch open. Wait for the actual fonts and room.
      await page.evaluate(async () => { await document.fonts.ready; });
      page.off("response", onResponse);
      // Verify CSS and self-hosted .woff2 fonts loaded cleanly with zero degraded asset fallback.
      expect(stylesheetStatuses).toContain(200);
      expect(fontResponses.length).toBeGreaterThan(0);
      for (const entry of fontResponses) {
        expect(entry.status, `font ${entry.url} should return HTTP 200`).toBe(200);
      }
      await expect(page.locator('[data-asset-status="degraded"]')).toHaveCount(0);

      const stylingCheck = await page.evaluate(async () => {
        await document.fonts.ready;
        const loadedFamilies = new Set<string>();
        document.fonts.forEach((face) => {
          if (face.status === "loaded") {
            loadedFamilies.add(face.family.replaceAll(/^['"]+|['"]+$/g, ""));
          }
        });
        const shell = document.querySelector(".nw-shell");
        const shellBg = shell ? getComputedStyle(shell).backgroundColor : "";
        return {
          styleSheetCount: document.styleSheets.length,
          shellBg,
          loadedFamilies: [...loadedFamilies],
        };
      });
      expect(stylingCheck.styleSheetCount).toBeGreaterThan(0);
      expect(stylingCheck.shellBg).toBe("rgb(255, 255, 255)");
      expect(stylingCheck.loadedFamilies).toEqual(
        expect.arrayContaining(["Lato"]),
      );

      // Optional full-window desktop screenshot capture for review/timeline evidence.
      const screenshotPath = process.env.TERMINALQ_E2E_SCREENSHOT_PATH;
      if (screenshotPath) {
        await page.screenshot({ path: screenshotPath });
      }

      // 6. Presentation-only roster filtering and keyboard shortcuts ('/' and 'Esc').
      const apiRequestsDuringFilter: string[] = [];
      const onRequest = (request: { url(): string }) => {
        if (request.url().includes("/api/v1/")) {
          apiRequestsDuringFilter.push(request.url());
        }
      };
      page.on("request", onRequest);

      const allDispatchesButton = page.locator(".nw-desk-rail button.nw-agent-row").first();
      const deskWireButton = page
        .locator(".nw-desk-rail button.nw-agent-row")
        .filter({ hasText: "Desk Wire" });
      const riskDeskButton = page
        .locator(".nw-desk-rail button.nw-agent-row")
        .filter({ hasText: "Risk Desk" });

      await deskWireButton.click();
      await expect(deskWireButton).toHaveAttribute("aria-pressed", "true");
      await expect(allDispatchesButton).toHaveAttribute("aria-pressed", "false");
      await expect(page.locator(".nw-wire-filter-label")).toHaveText(
        "Participant filter · Desk Wire",
      );
      await expect(dispatchCards).toHaveCount(totalDispatches);
      expect(apiRequestsDuringFilter).toEqual([]);

      await riskDeskButton.click();
      await expect(riskDeskButton).toHaveAttribute("aria-pressed", "true");
      await expect(deskWireButton).toHaveAttribute("aria-pressed", "false");
      await expect(page.locator(".nw-wire-filter-label")).toHaveText(
        "Participant filter · Risk Desk",
      );
      await expect(dispatchCards).toHaveCount(0);
      await expect(
        page.getByText("No dispatches match the current participant filter."),
      ).toBeVisible();
      expect(apiRequestsDuringFilter).toEqual([]);

      // Pressing Escape clears the active participant filter without hitting the backend.
      await page.keyboard.press("Escape");
      await expect(allDispatchesButton).toHaveAttribute("aria-pressed", "true");
      await expect(riskDeskButton).toHaveAttribute("aria-pressed", "false");
      await expect(page.locator(".nw-wire-filter-label")).toHaveCount(0);
      await expect(dispatchCards).toHaveCount(totalDispatches);
      expect(apiRequestsDuringFilter).toEqual([]);

      // Pressing '/' while focused on a non-input control inside the shell focuses Ask the desk.
      await allDispatchesButton.focus();
      const askInput = page.locator("#night-wire-ask-input");
      await expect(askInput).not.toBeFocused();
      await page.keyboard.press("/");
      await expect(askInput).toBeFocused();

      // Typing '/' while already focused in the input inserts the character normally.
      await page.keyboard.type("/");
      await expect(askInput).toHaveValue("/");
      await expect(askInput).toBeFocused();
      page.off("request", onRequest);

      // 7. Loading journey: throttle browser latency via CDP (zero mocked responses) to observe
      // the real first-paint loading skeleton before the real tq snapshot resolves.
      const cdp = await context.newCDPSession(page);
      await cdp.send("Network.enable");
      await cdp.send("Network.emulateNetworkConditions", {
        offline: false,
        latency: 600,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
      await page.goto(`${backend.origin}/`, { waitUntil: "domcontentloaded" });
      await expect(main).toHaveAttribute("data-room-state", "loading");
      await expect(main).toHaveAttribute("aria-busy", "true");
      await expect(page.getByText("Restoring your saved room…")).toBeVisible();
      await expect(page.getByText("Loading brief…")).toBeVisible();

      await cdp.send("Network.emulateNetworkConditions", {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
      await expect(main).toHaveAttribute("data-room-state", "ready");
      await expect(main).toHaveAttribute("data-room-id", SEED_ROOM_ID);

      // 8. Degraded journey: block self-hosted .woff2 fonts at the browser network layer while
      // keeping all real backend API and shell responses intact.
      await cdp.send("Network.setBlockedURLs", { urls: ["*/*.woff2"] });
      await page.reload({ waitUntil: "load" });
      await expect(main).toHaveAttribute("data-room-state", "ready");
      const assetNotice = page.locator('[data-asset-status="degraded"]');
      await expect(assetNotice).toBeVisible();
      await expect(assetNotice).toContainText("Simplified view");
      await expect(assetNotice).toContainText("The reading surface remains usable.");
      await expect(page.getByRole("heading", { name: "Saved briefing" })).toBeVisible();
      await assetNotice.getByRole("button", { name: "Dismiss" }).click();
      await expect(assetNotice).toHaveCount(0);

      // 9. Failed journey: block /api/v1/preferences at the browser network layer to verify
      // fail-closed error presentation, then clear and verify recovery on reload.
      await cdp.send("Network.setBlockedURLs", { urls: ["*/api/v1/preferences"] });
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(main).toHaveAttribute("data-room-state", "error");
      await expect(main.locator('[data-state="interrupted"]')).toBeVisible();
      await expect(
        page.getByRole("heading", { name: "Could not restore saved room" }),
      ).toBeVisible();
      await expect(main.locator('[data-state="interrupted"] [role="status"]')).toHaveText("The saved room could not be restored.");

      await cdp.send("Network.setBlockedURLs", { urls: [] });
      await page.reload({ waitUntil: "load" });
      await expect(main).toHaveAttribute("data-room-state", "ready");
      await expect(main).toHaveAttribute("data-room-id", SEED_ROOM_ID);
      await expect(dispatchCards).toHaveCount(totalDispatches);
      await cdp.detach();
    } finally {
      await context.close();
    }
  });
});
