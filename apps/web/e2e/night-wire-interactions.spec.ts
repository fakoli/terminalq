import { expect, test as base } from "@playwright/test";

import {
  NIGHT_WIRE_ROOM_ID,
  isNightWirePlaywrightConfig,
  launchNightWireSyntheticSession,
  openNightWirePage,
  type NightWireSyntheticSession,
} from "./night-wire.playwright.config";

const test = base.extend<object, { liveSession: NightWireSyntheticSession }>({
  liveSession: [
    async ({ browser }, use, workerInfo) => {
      if (!isNightWirePlaywrightConfig(workerInfo.config.configFile)) {
        await use({
          origin: "",
          sessionId: "",
          cookies: [],
          stop: async () => undefined,
        });
        return;
      }
      const session = await launchNightWireSyntheticSession(browser, {
        label: "interactions",
        seedScenario: true,
      });
      try {
        await use(session);
      } finally {
        await session.stop();
      }
    },
    { scope: "worker" },
  ],
});

test.beforeEach(({}, testInfo) => {
  test.skip(
    !isNightWirePlaywrightConfig(testInfo.config.configFile),
    "Isolated Night Wire qualification suite: run with -c e2e/night-wire.playwright.config.ts",
  );
});

interface MatrixExpectation {
  readonly starterId: "str_aapl_earnings" | "str_portfolio_drift" | "str_nvda_print";
  readonly chipLabel: string;
  readonly riskBand: "conservative" | "balanced" | "active";
  readonly expectedStance: string;
  readonly expectedMoveContains: string;
  readonly expectedWindow: string;
  readonly expectedCapSnippet: string;
}

const THREE_BY_THREE_MATRIX: readonly MatrixExpectation[] = [
  // Scenario 1: AAPL · earnings (starts in Balanced)
  {
    starterId: "str_aapl_earnings",
    chipLabel: "AAPL · earnings",
    riskBand: "balanced",
    expectedStance: "HOLD & TRIM",
    expectedMoveContains: "$8,650",
    expectedWindow: "into strength, before 06 Jan",
    expectedCapSnippet: "15% single-name cap",
  },
  {
    starterId: "str_aapl_earnings",
    chipLabel: "AAPL · earnings",
    riskBand: "conservative",
    expectedStance: "CAP NOW",
    expectedMoveContains: "$14,750",
    expectedWindow: "before 06 Jan print",
    expectedCapSnippet: "10% single-name cap",
  },
  {
    starterId: "str_aapl_earnings",
    chipLabel: "AAPL · earnings",
    riskBand: "active",
    expectedStance: "HOLD THROUGH",
    expectedMoveContains: "no forced trim",
    expectedWindow: "re-check 07 Jan",
    expectedCapSnippet: "0.1 pts over the 22% single-name cap",
  },
  // Scenario 2: Portfolio drift (starts from Active, then Balanced, then Conservative)
  {
    starterId: "str_portfolio_drift",
    chipLabel: "Portfolio drift",
    riskBand: "active",
    expectedStance: "TOLERATE DRIFT",
    expectedMoveContains: "trim only above 96%",
    expectedWindow: "re-check 02 Jan",
    expectedCapSnippet: "22% single-name cap",
  },
  {
    starterId: "str_portfolio_drift",
    chipLabel: "Portfolio drift",
    riskBand: "balanced",
    expectedStance: "REBALANCE",
    expectedMoveContains: "$11,200",
    expectedWindow: "next two contributions, 02–16 Jan",
    expectedCapSnippet: "15% single-name cap",
  },
  {
    starterId: "str_portfolio_drift",
    chipLabel: "Portfolio drift",
    riskBand: "conservative",
    expectedStance: "CAP, THEN REBALANCE",
    expectedMoveContains: "$11,200 to BND + cap at 10%",
    expectedWindow: "over two contributions",
    expectedCapSnippet: "10% single-name cap",
  },
  // Scenario 3: NVDA · the print (starts from Conservative, then Balanced, then Active)
  {
    starterId: "str_nvda_print",
    chipLabel: "NVDA · the print",
    riskBand: "conservative",
    expectedStance: "HOLD · NO ADD",
    expectedMoveContains: "no change · 8.0% weight",
    expectedWindow: "through the print",
    expectedCapSnippet: "10% single-name cap",
  },
  {
    starterId: "str_nvda_print",
    chipLabel: "NVDA · the print",
    riskBand: "balanced",
    expectedStance: "HOLD THROUGH PRINT",
    expectedMoveContains: "no change · 8.0% weight",
    expectedWindow: "re-check after the guide",
    expectedCapSnippet: "15% single-name cap",
  },
  {
    starterId: "str_nvda_print",
    chipLabel: "NVDA · the print",
    riskBand: "active",
    expectedStance: "HOLD · ADD AFTER",
    expectedMoveContains: "add only after guide",
    expectedWindow: "after the print",
    expectedCapSnippet: "22% single-name cap",
  },
];

test.describe("Night Wire v2 live interactive E2E journeys (real synthetic backend, zero MSW)", () => {
  test("exercises all 3 scenarios x 3 risk bands with non-destructive re-briefing, row-aligned delta table, collapsed thread toggle, and no-op mandate save", async ({
    browser,
    liveSession,
  }) => {
    const { context, page, externalRequests, pageErrors } = await openNightWirePage(
      browser,
      liveSession,
      { viewport: { width: 1440, height: 900 } },
    );

    try {
      const riskSelect = page.locator("#nightwire-mandate-risk");
      const horizonSelect = page.locator("#nightwire-mandate-horizon");
      const coverageSelect = page.locator("#nightwire-mandate-coverage");
      const verdictStrip = page.locator(".nightwire-verdict");
      const bookFlag = page.locator(".nightwire-book-flag");
      const lede = page.locator(".nightwire-lede");

      let currentScenario: string = "str_aapl_earnings";
      let currentBand: string = "balanced";

      for (const cell of THREE_BY_THREE_MATRIX) {
        if (cell.starterId !== currentScenario) {
          const chip = page.locator(`.nightwire-chip[data-starter-id="${cell.starterId}"]`);
          await expect(chip).toHaveText(cell.chipLabel);
          await chip.click();
          await expect(chip).toHaveAttribute("aria-pressed", "true");
          currentScenario = cell.starterId;
        }

        if (cell.riskBand !== currentBand) {
          const prevVersion = Number(await lede.getAttribute("data-briefing-version"));
          const priorMandateId = await page
            .locator(".nightwire-panel-mandate")
            .getAttribute("data-mandate-id");
          expect(priorMandateId).toBeTruthy();
          const patchResponsePromise = page.waitForResponse(
            (res) =>
              res.url() === `${liveSession.origin}/api/v1/rooms/${NIGHT_WIRE_ROOM_ID}/mandate` &&
              res.request().method() === "PATCH",
          );
          await riskSelect.selectOption(cell.riskBand);
          const patchResponse = await patchResponsePromise;
          expect(patchResponse.status()).toBe(200);
          await expect(lede).toHaveAttribute("data-briefing-version", String(prevVersion + 1));

          // Chromium can discard a no-store PATCH body before Playwright reads it.
          // Once the UI has advanced, replay the exact keyed request for the stored result.
          const request = patchResponse.request();
          expect(request.postDataJSON().idempotency_key).toMatch(/\S/);
          const replay = await context.request.patch(request.url(), {
            headers: { Origin: liveSession.origin, "Content-Type": "application/json" },
            data: request.postDataBuffer()!,
            maxRedirects: 0,
          });
          expect(replay.status()).toBe(200);
          const patchJson = (await replay.json()) as {
            changed: boolean;
            rebrief_status: string;
            superseded_artifact_id: string | null;
            briefing_artifact_id: string | null;
          };
          expect(patchJson.changed).toBe(true);
          expect(patchJson.rebrief_status).toBe("completed");
          expect(patchJson.superseded_artifact_id).toBe(priorMandateId);
          expect(patchJson.briefing_artifact_id).toBeTruthy();
          expect(await lede.getAttribute("data-briefing-id")).toBe(patchJson.briefing_artifact_id);
          currentBand = cell.riskBand;
        }

        await expect(verdictStrip).toContainText(cell.expectedStance);
        await expect(verdictStrip).toContainText(cell.expectedMoveContains);
        await expect(verdictStrip).toContainText(cell.expectedWindow);
        await expect(bookFlag).toContainText(cell.expectedCapSnippet);
        await expect(bookFlag).toHaveAttribute("data-cap-status", "over");

        // Each fresh briefing thread collapses specialist dispatches by default (D001).
        const threadToggle = page.getByTestId("nightwire-thread-toggle");
        await expect(threadToggle).toBeVisible();
        await expect(threadToggle).toHaveAttribute("aria-expanded", "false");
        await expect(threadToggle).toContainText("5 specialist replies");
      }

      // Verify preserved briefing version history & row-aligned RebriefDeltaTable (T1004 / D004).
      const historyBar = page.locator(".nightwire-briefing-history");
      await expect(historyBar).toBeVisible();
      const versionButtons = historyBar.locator("button[data-briefing-version-button]");
      const totalVersionsBeforeNoop = await versionButtons.count();
      expect(totalVersionsBeforeNoop).toBeGreaterThanOrEqual(7);

      const currentVersionAttr = Number(await lede.getAttribute("data-briefing-version"));
      const compareBtn = historyBar.locator(".nightwire-version-compare-btn");
      // Server rebrief_comparisons opens the row-aligned Δ table by default on current v2+.
      await expect(compareBtn).toHaveAttribute("aria-expanded", "true");
      const comparePanel = historyBar.locator(".nightwire-version-compare");
      await expect(comparePanel).toBeVisible();
      await expect(comparePanel).toContainText("HOLD THROUGH PRINT");
      await expect(comparePanel).toContainText("HOLD · ADD AFTER");

      // Toggle Δ table closed and back open cleanly.
      await compareBtn.click();
      await expect(compareBtn).toHaveAttribute("aria-expanded", "false");
      await expect(comparePanel).toHaveCount(0);
      await compareBtn.click();
      await expect(compareBtn).toHaveAttribute("aria-expanded", "true");
      await expect(comparePanel).toBeVisible();

      // Inspect a preserved prior briefing directly, then return to current.
      const priorBtn = versionButtons.nth(1);
      await priorBtn.click();
      await expect(lede).toHaveAttribute("data-briefing-status", "superseded");
      await expect(page.locator(".nightwire-lede-archived-badge")).toContainText("superseded");
      await historyBar.getByRole("button", { name: /Return to current/i }).click();
      await expect(lede).toHaveAttribute("data-briefing-status", "current");
      await expect(lede).toHaveAttribute("data-briefing-version", String(currentVersionAttr));

      // Verify Horizon & Coverage mandate dropdowns also trigger real PATCH updates.
      await horizonSelect.selectOption("5y");
      await expect(page.locator(".nightwire-mandate-status")).toContainText("5Y");
      await coverageSelect.selectOption("global");
      await expect(page.locator(".nightwire-mandate-status")).toContainText("GLOBAL");

      const versionsAfterDropdowns = await versionButtons.count();
      const revisionAfterDropdowns = Number(
        await page.locator(".nightwire-panel-mandate").getAttribute("data-mandate-revision"),
      );

      // No-op mandate save emits NO new version, NO re-brief work, and leaves revision unchanged (D004).
      const snapshotBeforeNoopRes = await context.request.get(
        `${liveSession.origin}/api/v1/rooms/${NIGHT_WIRE_ROOM_ID}/snapshot`,
        { headers: { Accept: "application/json" } },
      );
      expect(snapshotBeforeNoopRes.status()).toBe(200);
      const snapshotBeforeNoop = (await snapshotBeforeNoopRes.json()) as { revision: number };

      const noopPatchRes = await context.request.patch(
        `${liveSession.origin}/api/v1/rooms/${NIGHT_WIRE_ROOM_ID}/mandate`,
        {
          headers: {
            Origin: liveSession.origin,
            "Content-Type": "application/json",
            Accept: "application/json",
          },
          data: {
            risk_band: "active",
            horizon: "5y",
            coverage: "global",
            expected_revision: snapshotBeforeNoop.revision,
            idempotency_key: "nw-e2e-noop-mandate-check-1",
          },
        },
      );
      expect(noopPatchRes.status()).toBe(200);
      const noopJson = (await noopPatchRes.json()) as {
        changed: boolean;
        rebrief_status: string;
        room_revision: number;
      };
      expect(noopJson.changed).toBe(false);
      expect(noopJson.rebrief_status).toBe("unchanged");
      expect(noopJson.room_revision).toBe(snapshotBeforeNoop.revision);

      // Reload to prove no extra briefing version or mandate revision was persisted.
      await page.reload({ waitUntil: "load" });
      await expect(page.locator("main#night-wire-main")).toHaveAttribute(
        "data-workspace-state",
        "ready",
      );
      expect(await historyBar.locator("button[data-briefing-version-button]").count()).toBe(
        versionsAfterDropdowns,
      );
      expect(
        Number(
          await page.locator(".nightwire-panel-mandate").getAttribute("data-mandate-revision"),
        ),
      ).toBe(revisionAfterDropdowns);

      expect(externalRequests).toEqual([]);
      expect(pageErrors).toEqual([]);
    } finally {
      await context.close();
    }
  });

  test("verifies collapsed thread toggle preservation (D001), D004 jump pill, @mention autocomplete/preview, book prefill, roster filter, disclosures, scope fallback, and multi-room live send", async ({
    browser,
  }) => {
    const isolatedSession = await launchNightWireSyntheticSession(browser, {
      label: "interactions-controls",
      seedScenario: true,
    });
    try {
      const { context, page, externalRequests, pageErrors } = await openNightWirePage(
        browser,
        isolatedSession,
        { viewport: { width: 1440, height: 900 } },
      );
      try {
        const askInput = page.locator("#nightwire-ask-input");
        const allButton = page.locator('.nightwire-desk button[data-agent="ALL"]');
        const vigilButton = page.locator('.nightwire-desk button[data-agent="VIGIL"]');
        const quillButton = page.locator('.nightwire-desk button[data-agent="QUILL"]');

        // 0. Collapsed thread defaults to aria-expanded="false", expands on click, and preserves manual toggle across updates (D001).
        const threadToggle = page.getByTestId("nightwire-thread-toggle");
        await expect(threadToggle).toHaveAttribute("aria-expanded", "false");
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(0);
        await threadToggle.click();
        await expect(threadToggle).toHaveAttribute("aria-expanded", "true");
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);

        // Trigger PINNED jump pill focus and verify manual expand toggle stays preserved (D001).
        await page.getByTestId("nightwire-pin-pill").click();
        await expect(page.locator(".nightwire-lede")).toBeFocused();
        await expect(threadToggle).toHaveAttribute("aria-expanded", "true");
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(5);

        // 1. Book row clicks prefill the ask bar and focus input without auto-submitting.
        const submissionPosts: Array<{ url: string; body: unknown }> = [];
        let apiCallsDuringFilter = 0;
        let trackingFilterCalls = false;

        page.on("request", (req) => {
          const url = req.url();
          if (trackingFilterCalls && url.includes("/api/v1/")) {
            apiCallsDuringFilter += 1;
          }
          if (
            url.endsWith(`/api/v1/rooms/${NIGHT_WIRE_ROOM_ID}/submissions`) &&
            req.method() === "POST"
          ) {
            try {
              submissionPosts.push({ url, body: JSON.parse(req.postData() ?? "{}") });
            } catch {
              submissionPosts.push({ url, body: null });
            }
          }
        });

        await page.locator('.nightwire-book-row[data-symbol="NVDA"] button').click();
        await expect(askInput).toHaveValue("Brief the desk on NVDA.");
        await expect(askInput).toBeFocused();
        expect(submissionPosts).toHaveLength(0);

        // Clicking a non-button cell in the AAPL row also prefills without submitting.
        await page.locator('.nightwire-book-row[data-symbol="AAPL"] td').nth(1).click();
        await expect(askInput).toHaveValue("Brief the desk on AAPL.");
        await expect(askInput).toBeFocused();
        expect(submissionPosts).toHaveLength(0);

        // 2. Roster clicks + Escape filter strictly presentation-only (zero API traffic, preserves draft text).
        trackingFilterCalls = true;
        await vigilButton.click();
        await expect(vigilButton).toHaveAttribute("aria-pressed", "true");
        await expect(allButton).toHaveAttribute("aria-pressed", "false");
        await expect(page.locator(".nightwire-wire-top .nightwire-micro")).toHaveText("Filter · VIGIL");
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(1);
        await expect(page.locator(".nightwire-dispatch").first()).toHaveAttribute(
          "data-agent",
          "VIGIL",
        );
        await expect(page.locator(".nightwire-dispatch").first()).toHaveAttribute(
          "data-dissent",
          "true",
        );
        await expect(page.locator(".nightwire-stack-head")).toContainText("5 filed · 1 dissent");
        await expect(page.locator('[data-server-count="filed"]')).toHaveText("5 filed");

        // Escape clears the active filter without wiping ask draft or calling the backend.
        await page.keyboard.press("Escape");
        await expect(allButton).toHaveAttribute("aria-pressed", "true");
        await expect(vigilButton).toHaveAttribute("aria-pressed", "false");
        await expect(page.locator(".nightwire-wire-top .nightwire-micro")).toHaveCount(0);
        await expect(askInput).toHaveValue("Brief the desk on AAPL.");

        // Clicking an already-selected agent toggles back to ALL DISPATCHES.
        await quillButton.click();
        await expect(quillButton).toHaveAttribute("aria-pressed", "true");
        await quillButton.click();
        await expect(allButton).toHaveAttribute("aria-pressed", "true");
        expect(apiCallsDuringFilter, "Roster filter must be strictly presentation-only").toBe(0);
        trackingFilterCalls = false;

        // 3. '/' focuses input; live '@mention' autocomplete listbox & RESPONDERS preview strip (TQ-135 / D010).
        await quillButton.click();
        await expect(quillButton).toHaveAttribute("aria-pressed", "true");
        await expect(askInput).not.toBeFocused();

        await page.keyboard.press("/");
        await expect(askInput).toBeFocused();
        await askInput.fill("");
        await askInput.type("@vig");
        const mentionPopover = page.locator('[data-mention-popover="open"]');
        await expect(mentionPopover).toBeVisible();
        await mentionPopover.locator('[role="option"]').first().click();
        await expect(page.locator(".nightwire-mention-preview")).toBeVisible();
        await expect(page.locator(".nightwire-mention-preview")).toContainText("Replies from");
        await expect(page.locator(".nightwire-mention-preview")).toContainText("Filter unchanged");

        await askInput.fill("@risk @macro How exposed am I to AAPL into the earnings print?");
        await page.keyboard.press("Enter");

        await expect.poll(() => submissionPosts.length).toBe(1);
        const addressedBody = submissionPosts[0]!.body as {
          prompt?: string;
          addressed_principal_ids?: string[];
        };
        expect(addressedBody.addressed_principal_ids).toEqual(["prn_vigil_bot", "prn_mara_bot"]);
        await expect(page.locator("main#night-wire-main")).toHaveAttribute(
          "data-workspace-state",
          "ready",
        );
        // Visual filter remains cleanly separated from @agent execution addressing.
        await expect(quillButton).toHaveAttribute("aria-pressed", "true");
        await page.keyboard.press("Escape");
        await expect(allButton).toHaveAttribute("aria-pressed", "true");

        // 4. Source chips, Show query (after expanding collapsed thread), and SHOW FULL LEDGER toggle cleanly.
        const ledeChip = page.locator(".nightwire-lede .nightwire-src-chip").first();
        await expect(ledeChip).toHaveAttribute("aria-expanded", "false");
        await ledeChip.click();
        await expect(ledeChip).toHaveAttribute("aria-expanded", "true");
        await expect(page.locator(".nightwire-lede .nightwire-src-details")).toBeVisible();
        await ledeChip.click();
        await expect(ledeChip).toHaveAttribute("aria-expanded", "false");
        await expect(page.locator(".nightwire-lede .nightwire-src-details")).toHaveCount(0);

        const activeToggle = page.getByTestId("nightwire-thread-toggle");
        if ((await activeToggle.getAttribute("aria-expanded")) === "false") {
          await activeToggle.click();
        }
        const dispatchChip = page.locator(".nightwire-dispatch .nightwire-src-chip").first();
        await dispatchChip.click();
        await expect(dispatchChip).toHaveAttribute("aria-expanded", "true");
        await expect(page.locator(".nightwire-dispatch .nightwire-src-details").first()).toBeVisible();
        await dispatchChip.click();
        await expect(dispatchChip).toHaveAttribute("aria-expanded", "false");

        const queryToggle = page.locator(".nightwire-query-toggle").first();
        await expect(queryToggle).toHaveText("Show query");
        await queryToggle.click();
        await expect(queryToggle).toHaveText("Hide query");
        await expect(queryToggle).toHaveAttribute("aria-expanded", "true");
        await expect(page.locator("pre.nightwire-query-block").first()).toBeVisible();
        await queryToggle.click();
        await expect(queryToggle).toHaveText("Show query");
        await expect(page.locator("pre.nightwire-query-block")).toHaveCount(0);

        // Conflict-first Ledger: 3 rows collapsed with flagged conflict row visible immediately.
        const ledgerRows = page.locator(".nightwire-ledger-row");
        await expect(ledgerRows).toHaveCount(3);
        await expect(page.locator('.nightwire-ledger-row[data-status="flag"]')).toBeVisible();
        const ledgerToggle = page.locator(".nightwire-ledger-toggle");
        await expect(ledgerToggle).toHaveText(/Show full ledger/i);
        await ledgerToggle.click();
        await expect(ledgerToggle).toHaveAttribute("aria-expanded", "true");
        await expect(ledgerToggle).toHaveText(/Collapse ledger/i);
        expect(await ledgerRows.count()).toBeGreaterThan(3);
        await ledgerToggle.click();
        await expect(ledgerToggle).toHaveAttribute("aria-expanded", "false");
        await expect(ledgerRows).toHaveCount(3);

        // 5. Unmatched prompt renders honest scope explanation (D007) with zero fabricated dispatches.
        const scopeResponsePromise = page.waitForResponse(
          (res) =>
            res.url().endsWith(`/api/v1/rooms/${NIGHT_WIRE_ROOM_ID}/submissions`) &&
            res.request().method() === "POST",
        );
        await askInput.fill("Should I buy 10x leveraged Bitcoin futures tomorrow?");
        await page.locator("button.nightwire-ask-send").click();
        const scopeRes = await scopeResponsePromise;
        expect(scopeRes.status()).toBe(200);
        const scopeJson = (await scopeRes.json()) as {
          status: string;
          lede: string | null;
          dispatches: unknown[];
          artifact_ids: unknown[];
          scope_explanation: string | null;
        };
        expect(scopeJson.status).toBe("unsupported");
        expect(scopeJson.lede).toBeNull();
        expect(scopeJson.dispatches).toEqual([]);
        expect(scopeJson.artifact_ids).toEqual([]);
        expect(scopeJson.scope_explanation).toBeTruthy();

        const scopeCard = page.locator('[data-nightwire-state="scope-sheet"]');
        await expect(scopeCard).toBeVisible();
        await expect(scopeCard).toContainText("This question is outside the demo");
        await expect(scopeCard).toContainText("No market analysis was generated.");
        await scopeCard.getByText("Available questions and specialist roles").click();
        await expect(scopeCard.locator("details p")).toBeVisible();
        await expect(scopeCard).toContainText(scopeJson.scope_explanation!);
        await expect(scopeCard).toContainText("AAPL");
        await expect(scopeCard).toContainText("NVDA");
        await expect(page.locator(".nightwire-dispatch")).toHaveCount(0);

        // Recover cleanly from scope sheet by picking an authored scenario chip.
        await page.getByRole("button", { name: "Portfolio drift" }).click();
        await expect(page.locator("main#night-wire-main")).toHaveAttribute(
          "data-workspace-state",
          "ready",
        );
        await expect(page.locator(".nightwire-verdict")).toContainText("REBALANCE");

        // 5b. D004 conditional auto-scroll: with VIGIL filter active so dispatch card stays expanded
        //     across re-briefing (> 120px overflow), scroll to top, trigger mandate re-brief, and
        //     unconditionally verify scroll position is preserved and "↓ New reply" jump pill appears & jumps.
        await vigilButton.click();
        await expect(vigilButton).toHaveAttribute("aria-pressed", "true");
        // Expand a source chip so the filtered wire comfortably exceeds clientHeight + 120px before & after re-brief.
        await page.locator(".nightwire-lede .nightwire-src-chip").first().click();
        const preRebriefScroll = await page.evaluate(() => {
          const scroller = document.querySelector(".nightwire-wire-scroll");
          if (!scroller) return { overflow: 0, scrollTop: -1 };
          scroller.scrollTo({ top: 0, behavior: "instant" });
          scroller.dispatchEvent(new Event("scroll"));
          return {
            overflow: scroller.scrollHeight - scroller.clientHeight,
            scrollTop: Math.round(scroller.scrollTop),
          };
        });
        expect(
          preRebriefScroll.overflow,
          "Filtered wire with open source disclosure must overflow > 120px",
        ).toBeGreaterThan(120);
        expect(preRebriefScroll.scrollTop).toBe(0);

        // Trigger real mandate re-brief while scrolled to top (isNearBottom === false).
        await page.locator("#nightwire-mandate-risk").selectOption("conservative");
        await expect(page.locator(".nightwire-verdict")).toContainText("CAP, THEN REBALANCE");

        const jumpPill = page.getByTestId("nightwire-new-reply-pill");
        await expect(jumpPill).toBeVisible();
        const preservedScrollTop = await page.evaluate(
          () => document.querySelector(".nightwire-wire-scroll")?.scrollTop ?? -1,
        );
        expect(preservedScrollTop, "Scroll position must stay preserved at top when scrolled up").toBe(
          0,
        );

        // Clicking "↓ New reply" scrolls near the bottom and dismisses the pill.
        await jumpPill.click();
        await expect(jumpPill).toHaveCount(0);
        await expect
          .poll(async () =>
            page.evaluate(() => {
              const scroller = document.querySelector(".nightwire-wire-scroll");
              if (!scroller) return { distance: 9999, scrollTop: 0 };
              return {
                distance: Math.round(scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight),
                scrollTop: Math.round(scroller.scrollTop),
              };
            }),
          )
          .toEqual(expect.objectContaining({ distance: 0 }));

        // Now parked at bottom (isNearBottom === true): another re-brief auto-scrolls with zero jump pill.
        await page.locator("#nightwire-mandate-risk").selectOption("balanced");
        await expect(page.locator(".nightwire-verdict")).toContainText("REBALANCE");
        await expect(jumpPill).toHaveCount(0);
        await expect
          .poll(async () =>
            page.evaluate(() => {
              const scroller = document.querySelector(".nightwire-wire-scroll");
              if (!scroller) return 9999;
              return Math.round(scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight);
            }),
          )
          .toBeLessThanOrEqual(120);

        // Reset filter cleanly before multi-room journey.
        await page.keyboard.press("Escape");
        await expect(allButton).toHaveAttribute("aria-pressed", "true");

        // 6. Multi-room creation (+ NEW) mounts RoomsWorkspaceLayout and sends a live message cleanly.
        await page.locator(".nightwire-rail-new-btn").click();
        const createDialog = page.getByRole("dialog", { name: /Create room/i });
        await expect(createDialog).toBeVisible();
        await createDialog.getByLabel(/Room title/i).fill("NVDA Print War-Room");
        await createDialog.getByRole("button", { name: /Create room/i }).click();
        await expect(createDialog).toHaveCount(0);

        await expect(page.locator(".tq-rooms-shell")).toBeVisible();
        await expect(page.getByTestId("masthead-privacy-button")).toBeVisible();
        const roomComposerInput = page.locator(".tq-rooms-composer-dock textarea, .tq-rooms-composer-dock input[type='text']").first();
        await expect(roomComposerInput).toBeVisible();
        const roomSendButton = page.locator('.tq-rooms-composer-dock button[type="submit"]').first();
        await expect(roomSendButton).toBeVisible();

        // DESIGN.md check: Send button sits horizontally inline next to the textarea at desktop width.
        const desktopInputBox = await roomComposerInput.boundingBox();
        const desktopSendBox = await roomSendButton.boundingBox();
        expect(desktopInputBox).toBeTruthy();
        expect(desktopSendBox).toBeTruthy();
        expect(desktopSendBox!.x).toBeGreaterThanOrEqual(desktopInputBox!.x + desktopInputBox!.width - 2);
        expect(Math.abs(desktopSendBox!.y - desktopInputBox!.y)).toBeLessThanOrEqual(desktopInputBox!.height);

        await roomComposerInput.fill("Checking NVDA margin guide ahead of close.");
        await roomSendButton.click();
        await expect(page.locator(".tq-rooms-main")).toContainText(
          "Checking NVDA margin guide ahead of close.",
        );

        // DESIGN.md check: at mobile 390x844, Privacy/Inspector collapse into the hamburger menu,
        // the Send button remains horizontally inline beside the textarea, and overflow is 0px.
        await page.setViewportSize({ width: 390, height: 844 });
        await expect(page.getByTestId("mobile-menu-button")).toBeVisible();
        await expect(page.getByTestId("masthead-privacy-button")).toBeHidden();
        const mobileInputBox = await roomComposerInput.boundingBox();
        const mobileSendBox = await roomSendButton.boundingBox();
        expect(mobileInputBox).toBeTruthy();
        expect(mobileSendBox).toBeTruthy();
        expect(mobileSendBox!.x).toBeGreaterThanOrEqual(mobileInputBox!.x + mobileInputBox!.width - 2);
        expect(Math.abs(mobileSendBox!.y - mobileInputBox!.y)).toBeLessThanOrEqual(mobileInputBox!.height);
        const mobileOverflow = await page.evaluate(() => ({
          scrollWidth: document.documentElement.scrollWidth,
          clientWidth: document.documentElement.clientWidth,
        }));
        expect(mobileOverflow.scrollWidth).toBeLessThanOrEqual(mobileOverflow.clientWidth);

        expect(externalRequests).toEqual([]);
        expect(pageErrors).toEqual([]);
      } finally {
        await context.close();
      }
    } finally {
      await isolatedSession.stop();
    }
  });
});
