import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotCharacterSheetModal } from "../src/components/BotCharacterSheetModal";
import type {
  BotLoadoutFullResponse,
  ExtensionsCatalogSnapshot,
} from "../src/api/botExtensionsTypes";

afterEach(() => {
  cleanup();
});

const SAMPLE_CATALOG: ExtensionsCatalogSnapshot = {
  tools: [
    {
      id: "web_search",
      name: "Web Search",
      category: "internet",
      summary: "Search live web.",
      requires_internet: true,
      builtin: true,
    },
    {
      id: "fred_macro",
      name: "FRED Macro Data",
      category: "finance",
      summary: "Fetch FRED series.",
      requires_internet: true,
      builtin: true,
    },
    {
      id: "deterministic_calculate",
      name: "Deterministic Calculator",
      category: "local",
      summary: "Exact math.",
      requires_internet: false,
      builtin: true,
    },
  ],
  skills: [
    {
      id: "skill_macro_regime",
      name: "Macro Regime Brief",
      category: "macro",
      summary: "Rates and macro regime framing.",
      prompt_markdown: "Anchor to yields and policy rates.",
      tags: ["macro"],
      builtin: true,
      enabled: true,
      created_at: "2026-12-27T00:00:00Z",
      updated_at: "2026-12-27T00:00:00Z",
    },
  ],
  plugins: [
    {
      id: "plugin_macro_live_web",
      name: "Macro & Live Web Pack",
      category: "macro",
      summary: "Bundled macro tools and skills.",
      tool_ids: ["web_search", "fred_macro"],
      skill_ids: ["skill_macro_regime"],
      mcp_ids: [],
      default_domains: ["fred.stlouisfed.org", "reuters.com"],
      builtin: true,
      enabled: true,
      created_at: "2026-12-27T00:00:00Z",
      updated_at: "2026-12-27T00:00:00Z",
    },
  ],
  mcps: [
    {
      id: "mcp_local_template",
      name: "Local HTTP MCP",
      category: "mcp",
      summary: "Local read-only MCP.",
      transport: "http",
      endpoint_or_command: "http://127.0.0.1:8787/mcp",
      args: [],
      allowed_tools: [],
      read_only: true,
      allow_loopback: true,
      timeout_ms: 10000,
      builtin: true,
      enabled: true,
      created_at: "2026-12-27T00:00:00Z",
      updated_at: "2026-12-27T00:00:00Z",
    },
  ],
};

const MARA_DETAIL: BotLoadoutFullResponse = {
  bot_id: "bot_mara",
  principal_id: "prn_mara_bot",
  display_name: "Mara",
  role: "Markets & macro strategist",
  instructions: "Analyze macro regimes and verify live rates.",
  model_id: "NemoChonk-Nano-95B-A7B-Preview",
  provider_alias: "local_anvil",
  current_version: 2,
  revision: 2,
  effective_tool_ids: ["web_search", "fred_macro", "deterministic_calculate"],
  effective_skill_ids: ["skill_macro_regime"],
  effective_mcp_ids: [],
  loadout: {
    bot_id: "bot_mara",
    avatar_character: "mara",
    attributes: { rigor: 78, depth: 82, skepticism: 72, tool_initiative: 88 },
    internet_enabled: true,
    egress_mode: "denylist",
    egress_domains: [],
    tool_ids: ["web_search", "fred_macro", "deterministic_calculate"],
    skill_ids: ["skill_macro_regime"],
    plugin_ids: ["plugin_macro_live_web"],
    mcp_ids: [],
    heartbeat: {
      enabled: false,
      interval_seconds: 900,
      prompt: "Check macro catalysts.",
      suppress_noop: true,
      status: "off",
      last_checked_at: null,
      last_fired_at: null,
      last_outcome: null,
      fire_count: 0,
      noop_count: 0,
    },
    updated_at: "2026-12-27T00:00:00Z",
  },
};

describe("BotCharacterSheetModal", () => {
  it("applies internet access immediately, leaving unrelated edits and site changes for Save", async () => {
    const loadout = { ...MARA_DETAIL.loadout, internet_enabled: false, tool_ids: ["deterministic_calculate"], plugin_ids: [] };
    const apply = vi.fn().mockResolvedValue({
      ...MARA_DETAIL, loadout: { ...loadout, internet_enabled: true, tool_ids: [...loadout.tool_ids, "web_search"] },
    });
    const save = vi.fn();
    render(<BotCharacterSheetModal open mode="edit" roomTitle="Research" activeRoomId="rm_private"
      defaultModelId="local-model" initialBot={{ ...MARA_DETAIL, loadout }} catalog={SAMPLE_CATALOG}
      onClose={vi.fn()} onCreateBot={vi.fn()} onSaveBot={save} onApplyInternet={apply} />);
    fireEvent.change(screen.getByTestId("sheet-bot-name"), { target: { value: "Draft name" } });
    fireEvent.click(screen.getByTestId("sheet-tab-internet"));
    fireEvent.click(screen.getByTestId("sheet-internet-toggle"));
    await screen.findByText(/Internet access saved/);
    expect(apply).toHaveBeenCalledWith("bot_mara", { internet_enabled: true, tool_ids: ["deterministic_calculate", "web_search"] });
    fireEvent.click(screen.getByTestId("egress-mode-allowlist"));
    expect(screen.getByText("No websites are allowed yet.")).toBeTruthy();
    fireEvent.click(screen.getByTestId("sheet-internet-toggle"));
    expect(apply).toHaveBeenCalledTimes(1);
    expect(save).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("sheet-save-button"));
    expect(save).toHaveBeenCalledWith("bot_mara", expect.objectContaining({
      display_name: "Draft name", internet_enabled: false, egress_mode: "allowlist",
    }));
  });

  it("announces a pending internet change and keeps the saved state on an unconfirmed change", async () => {
    let rejectChange!: (error: Error) => void;
    const pending = new Promise<BotLoadoutFullResponse>((_, reject) => { rejectChange = reject; });
    const apply = vi.fn().mockReturnValueOnce(pending).mockResolvedValueOnce({
      ...MARA_DETAIL, loadout: { ...MARA_DETAIL.loadout, internet_enabled: false },
    });
    render(<BotCharacterSheetModal open mode="edit" roomTitle="Research" activeRoomId="rm_private"
      defaultModelId="local-model" initialBot={MARA_DETAIL} catalog={SAMPLE_CATALOG}
      onClose={vi.fn()} onCreateBot={vi.fn()} onSaveBot={vi.fn()} onApplyInternet={apply} />);
    fireEvent.click(screen.getByTestId("sheet-tab-internet"));
    expect(screen.getByText(/saves immediately for new messages in every room/)).toBeTruthy();
    const internet = screen.getByTestId("sheet-internet-toggle") as HTMLInputElement;
    fireEvent.click(internet);
    expect(screen.getByRole("status").textContent).toContain("Saving internet access");
    expect(internet.disabled).toBe(true);
    expect(screen.getByTestId("sheet-save-button")).toHaveProperty("disabled", true);
    expect(apply).toHaveBeenCalledExactlyOnceWith("bot_mara", { internet_enabled: false });
    rejectChange(new Error("Private error details"));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Couldn’t confirm internet access");
    expect(alert.textContent).not.toContain("Private error details");
    expect(screen.queryByText(/Internet access (saved|is off)/)).toBeNull();
    expect(internet.checked).toBe(true);
    expect(internet.disabled).toBe(false);
    fireEvent.click(internet);
    await screen.findByText("Internet access is off for new requests in every room.");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(internet.checked).toBe(false);
  });

  it.each([
    ["loadout", "tool-card-deterministic_calculate", { tool_ids: ["web_search", "fred_macro"] }],
    ["plugins", "plugin-card-plugin_macro_live_web", { plugin_ids: [] }],
  ] as const)("keeps pending %s changes together with internet access until Save", (tab, card, changes) => {
    const apply = vi.fn();
    const save = vi.fn();
    render(<BotCharacterSheetModal open mode="edit" roomTitle="Research" activeRoomId="rm_private"
      defaultModelId="local-model" initialBot={MARA_DETAIL} catalog={SAMPLE_CATALOG}
      onClose={vi.fn()} onCreateBot={vi.fn()} onSaveBot={save} onApplyInternet={apply} />);
    fireEvent.click(screen.getByTestId(`sheet-tab-${tab}`));
    fireEvent.click(within(screen.getByTestId(card)).getByRole("checkbox"));
    fireEvent.click(screen.getByTestId("sheet-tab-internet"));
    expect(screen.getByText(/Save changes to apply your website and tool choices together/)).toBeTruthy();
    fireEvent.click(screen.getByTestId("sheet-internet-toggle"));
    expect(apply).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("sheet-save-button"));
    expect(save).toHaveBeenCalledExactlyOnceWith("bot_mara", expect.objectContaining({
      internet_enabled: false, ...changes,
    }));
  });

  it("loads Mara's internet, attributes, and system prompt in edit mode and saves updates", async () => {
    const onSaveBot = vi.fn().mockResolvedValue(undefined);
    render(
      <BotCharacterSheetModal
        open={true}
        mode="edit"
        roomTitle="Private Desk"
        activeRoomId="rm_private"
        defaultModelId="local-model"
        initialBot={MARA_DETAIL}
        catalog={SAMPLE_CATALOG}
        onClose={vi.fn()}
        onCreateBot={vi.fn()}
        onSaveBot={onSaveBot}
      />,
    );

    expect((screen.getByTestId("sheet-bot-name") as HTMLInputElement).value).toBe("Mara");
    expect((screen.getByTestId("sheet-system-prompt") as HTMLTextAreaElement).value).toBe(
      "Analyze macro regimes and verify live rates.",
    );

    // Switch to Internet & Egress tab -> switch to allowlist & add sec.gov
    fireEvent.click(screen.getByTestId("sheet-tab-internet"));
    expect((screen.getByTestId("sheet-internet-toggle") as HTMLInputElement).checked).toBe(true);
    fireEvent.click(screen.getByTestId("egress-mode-allowlist"));
    fireEvent.change(screen.getByTestId("egress-domain-input"), {
      target: { value: "sec.gov" },
    });
    fireEvent.click(screen.getByTestId("egress-domain-add"));

    // Switch to Heartbeat tab -> enable heartbeat with 300s interval
    fireEvent.click(screen.getByTestId("sheet-tab-heartbeat"));
    fireEvent.click(screen.getByTestId("sheet-heartbeat-toggle"));
    fireEvent.change(screen.getByTestId("sheet-heartbeat-interval"), {
      target: { value: "300" },
    });

    fireEvent.click(screen.getByTestId("sheet-save-button"));
    await waitFor(() => {
      expect(onSaveBot).toHaveBeenCalledTimes(1);
    });
    const [botId, payload] = onSaveBot.mock.calls[0] as [string, Record<string, unknown>];
    expect(botId).toBe("bot_mara");
    expect(payload.internet_enabled).toBe(true);
    expect(payload.egress_mode).toBe("allowlist");
    expect(payload.egress_domains).toEqual(["sec.gov"]);
    expect((payload.heartbeat as { enabled: boolean; interval_seconds: number }).enabled).toBe(true);
    expect(
      (payload.heartbeat as { enabled: boolean; interval_seconds: number }).interval_seconds,
    ).toBe(300);
  });

  it("applies an RPG archetype preset and creates a custom character bot", async () => {
    const onCreateBot = vi.fn().mockResolvedValue(undefined);
    render(
      <BotCharacterSheetModal
        open={true}
        mode="create"
        roomTitle="Private Desk"
        activeRoomId="rm_private"
        defaultModelId="local-model"
        initialBot={null}
        catalog={SAMPLE_CATALOG}
        onClose={vi.fn()}
        onCreateBot={onCreateBot}
        onSaveBot={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByTestId("archetype-macro_scout"));
    expect((screen.getByTestId("sheet-bot-name") as HTMLInputElement).value).toBe("Macro Scout");
    fireEvent.change(screen.getByTestId("sheet-bot-name"), {
      target: { value: "Rates Ranger" },
    });
    fireEvent.click(screen.getByTestId("sheet-save-button"));

    await waitFor(() => {
      expect(onCreateBot).toHaveBeenCalledTimes(1);
    });
    const [payload] = onCreateBot.mock.calls[0] as [
      { display_name: string; loadout: { internet_enabled: boolean; tool_ids: string[] } },
    ];
    expect(payload.display_name).toBe("Rates Ranger");
    expect(payload.loadout.internet_enabled).toBe(true);
    expect(payload.loadout.tool_ids).toContain("web_search");
  });

  it("removes deleted items from bot and plugin drafts without changing unrelated selections", async () => {
    const onSaveBot = vi.fn();
    render(
      <BotCharacterSheetModal
        open mode="edit" roomTitle="Private Desk" activeRoomId="rm_private" defaultModelId="local-model"
        initialBot={{
          ...MARA_DETAIL,
          loadout: { ...MARA_DETAIL.loadout, mcp_ids: ["mcp_local_template"] },
        }}
        catalog={{
          ...SAMPLE_CATALOG,
          skills: SAMPLE_CATALOG.skills.map(skill => ({ ...skill, builtin: false })),
          plugins: SAMPLE_CATALOG.plugins.map(plugin => ({ ...plugin, builtin: false })),
          mcps: SAMPLE_CATALOG.mcps.map(server => ({ ...server, builtin: false })),
        }}
        onClose={vi.fn()} onCreateBot={vi.fn()} onSaveBot={onSaveBot}
        onDeleteSkill={vi.fn()} onDeletePlugin={vi.fn()} onDeleteMcp={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByTestId("sheet-tab-catalog"));
    fireEvent.click(screen.getByTestId("catalog-subtab-plugins"));
    const skill = () => screen.getByRole("button", { name: "Macro Regime Brief" });
    fireEvent.click(skill());
    expect(skill().getAttribute("aria-pressed")).toBe("true");
    for (const kind of ["plugins", "skills", "mcps"]) {
      fireEvent.click(screen.getByTestId(`catalog-subtab-${kind}`));
      fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
      fireEvent.click(screen.getByRole("button", { name: "Delete from catalog" }));
      await screen.findByText("Removed from the catalog.");
    }
    fireEvent.click(screen.getByTestId("catalog-subtab-plugins"));
    expect(skill().getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTestId("sheet-tab-plugins").textContent).toContain("Plugins & MCP (0)");
    fireEvent.click(screen.getByTestId("sheet-save-button"));
    expect(onSaveBot).toHaveBeenCalledWith("bot_mara", expect.objectContaining({
      skill_ids: [], plugin_ids: [], mcp_ids: [], tool_ids: MARA_DETAIL.loadout.tool_ids,
    }));
  });

  it("previews the matching site rule and makes catalog removal explicit and retryable", async () => {
    const onDeletePlugin = vi.fn()
      .mockRejectedValueOnce(new Error("Plugin is in use."))
      .mockResolvedValueOnce(undefined);
    const onCreateBot = vi.fn();
    render(
      <BotCharacterSheetModal
        open
        mode="create"
        roomTitle="Private Desk"
        activeRoomId="rm_private"
        defaultModelId="local-model"
        initialBot={null}
        catalog={{
          ...SAMPLE_CATALOG,
          plugins: SAMPLE_CATALOG.plugins.map(plugin => ({ ...plugin, builtin: false })),
        }}
        onClose={vi.fn()}
        onDeletePlugin={onDeletePlugin}
        onCreateBot={onCreateBot}
        onSaveBot={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByTestId("sheet-tab-loadout"));
    const warning = screen.getByText(/selecting a web tool turns on internet access/i);
    expect(screen.getByRole("checkbox", { name: /Web Search/ }).getAttribute("aria-describedby"))
      .toBe(warning.id);
    fireEvent.click(screen.getByTestId("sheet-tab-plugins"));
    fireEvent.click(screen.getByText("Review sites"));
    expect(screen.getByText("fred.stlouisfed.org, reuters.com")).toBeTruthy();
    expect(screen.getByText(/turns on internet access in the draft/i)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Block these sites" }));
    expect(onCreateBot).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("sheet-tab-internet"));
    expect((screen.getByTestId("sheet-internet-toggle") as HTMLInputElement).checked).toBe(true);
    expect(screen.getByTestId("egress-mode-denylist").getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText("reuters.com", { selector: ".tq-rpg-domain-chip span" })).toBeTruthy();
    fireEvent.click(screen.getByTestId("egress-mode-allowlist"));
    fireEvent.click(screen.getByTestId("sheet-tab-plugins"));
    fireEvent.click(screen.getByText("Review sites"));
    expect(screen.getByRole("button", { name: "Allow these sites" })).toBeTruthy();
    fireEvent.click(screen.getByRole("checkbox", { name: "Macro & Live Web Pack" }));

    fireEvent.click(screen.getByTestId("sheet-tab-catalog"));
    fireEvent.click(screen.getByTestId("catalog-subtab-plugins"));
    fireEvent.click(screen.getByText("Delete", { selector: "summary" }));
    expect(onDeletePlugin).not.toHaveBeenCalled();
    const remove = screen.getByRole("button", { name: "Delete from catalog" });
    fireEvent.click(remove);
    expect((remove as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("sheet-save-button") as HTMLButtonElement).disabled).toBe(true);
    await screen.findByText("Plugin is in use.");
    expect(screen.getByTestId("sheet-tab-plugins").textContent).toContain("Plugins & MCP (1)");
    fireEvent.click(remove);
    await screen.findByText("Removed from the catalog.");
    expect(screen.getByTestId("sheet-tab-plugins").textContent).toContain("Plugins & MCP (0)");
    expect(onDeletePlugin).toHaveBeenCalledTimes(2);
    expect(onDeletePlugin).toHaveBeenCalledWith("plugin_macro_live_web");
    expect(onCreateBot).not.toHaveBeenCalled();
  });

  it("displays separated prompt layers, pads the configured 131k context window, and saves updates", () => {
    const onSaveBot = vi.fn().mockResolvedValue(undefined);
    render(
      <BotCharacterSheetModal
        open
        mode="edit"
        roomTitle="Dev Lounge"
        activeRoomId="rm_dev"
        defaultModelId="llm.primary"
        initialBot={MARA_DETAIL}
        catalog={SAMPLE_CATALOG}
        onClose={vi.fn()}
        onCreateBot={vi.fn()}
        onSaveBot={onSaveBot}
      />,
    );

    expect(screen.getByTestId("prompt-layers-panel")).toBeTruthy();
    expect(screen.getByTestId("prompt-layer-row-mandated")).toBeTruthy();
    expect(screen.getByTestId("prompt-layer-row-platform")).toBeTruthy();
    expect(screen.getByTestId("prompt-layer-row-role")).toBeTruthy();
    expect(screen.getByTestId("prompt-layer-row-skill:skill_macro_regime")).toBeTruthy();
    expect(screen.getByTestId("prompt-layer-row-user_instructions")).toBeTruthy();

    const effectiveText = screen.getByTestId("prompt-effective-context").textContent ?? "";
    const effectiveNum = Number(effectiveText.replace(/[^0-9]/g, ""));
    expect(effectiveNum).toBeGreaterThan(131_072);

    fireEvent.click(screen.getByTestId("context-preset-262k"));
    expect((screen.getByTestId("sheet-context-window") as HTMLInputElement).value).toBe("262144");
    fireEvent.click(screen.getByTestId("sheet-save-button"));
    expect(onSaveBot).toHaveBeenCalledWith(
      "bot_mara",
      expect.objectContaining({ context_window_tokens: 262_144 }),
    );
  });
});
