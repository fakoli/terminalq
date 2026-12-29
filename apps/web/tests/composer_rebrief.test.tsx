import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  RebriefComparison,
  RebriefDeltaTable,
  type RebriefComparisonSummary,
} from "../src/components/RebriefComparison";
import { useAddressingPreview } from "../src/hooks/useAddressingPreview";
import { AskZone, type AskZoneSubmitPayload } from "../src/nightwire/AskZone";
import { BriefingHistoryBar } from "../src/nightwire/BriefingHistoryBar";
import {
  analyzeMentionDraft,
  composeStarterDraft,
  extractMentionTokens,
  extractRawMentionHandles,
  findActiveMentionQuery,
  type WireBriefingArtifact,
  type WireMessagePreviewRequest,
  type WireMessagePreviewResult,
  type WireParticipant,
  type WireStarterPrompt,
  type WireVerdictArtifact,
} from "../src/nightwire/mentions";

const WEB_ROOT = resolve(import.meta.dirname, "..");

const DESK_PARTICIPANTS: readonly WireParticipant[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Demo Owner",
    handle: "@owner",
    role: "owner",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
  {
    principal_id: "prn_atlas_bot",
    kind: "bot",
    display_name: "Atlas",
    handle: "@atlas",
    callsign: "ATLAS",
    role: "bot",
    specialty: "Lead synthesis",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
  {
    principal_id: "prn_mara_bot",
    kind: "bot",
    display_name: "Mara",
    handle: "@macro",
    callsign: "MARA",
    role: "bot",
    specialty: "Equity analyst",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
  {
    principal_id: "prn_vigil_bot",
    kind: "bot",
    display_name: "Vigil",
    handle: "@risk",
    callsign: "VIGIL",
    role: "bot",
    specialty: "Risk officer",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
  {
    principal_id: "prn_quill_bot",
    kind: "bot",
    display_name: "Quill",
    handle: "@quill",
    callsign: "QUILL",
    role: "bot",
    specialty: "Filing clerk",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
  {
    principal_id: "prn_ledger_bot",
    kind: "bot",
    display_name: "Ledger",
    handle: "@ledger",
    callsign: "LEDGER",
    role: "bot",
    specialty: "Data verifier",
    status: "active",
    joined_at: "2026-12-22T22:40:00Z",
  },
];

const SERVER_PREVIEW_VIGIL_AND_TYPO: WireMessagePreviewResult = {
  room_id: "room_night_wire",
  roster_revision: 3,
  policy_revision: 2,
  addressing_mode: "explicit_selection",
  audience: [
    {
      principal_id: "prn_owner_human",
      kind: "human",
      display_name: "Demo Owner",
      handle: "@owner",
      room_role: "owner",
      reason: "room_member",
      eligible_to_respond: false,
    },
    {
      principal_id: "prn_vigil_bot",
      kind: "bot",
      display_name: "Vigil",
      handle: "@vigil",
      room_role: "member",
      reason: "mention",
      eligible_to_respond: true,
    },
  ],
  responders: [
    {
      principal_id: "prn_vigil_bot",
      kind: "bot",
      display_name: "Vigil",
      handle: "@vigil",
      room_role: "member",
      reason: "mention",
      eligible_to_respond: true,
    },
  ],
  ambiguous_mentions: [],
  unknown_mentions: ["@macro_typo"],
  convened_via_desk: false,
  broadcast_bound_exceeded: false,
  display_filter_ignored: true,
  estimated_bot_runs: 1,
};

const REBRIEF_COMPARISON_V1_V2: RebriefComparisonSummary = {
  comparison_id: "cmp_nw_v1_v2",
  room_id: "room_night_wire",
  previous_briefing_artifact_id: "brief_nw_0001",
  current_briefing_artifact_id: "brief_nw_0002",
  previous_version: 1,
  current_version: 2,
  mandate_artifact_id: "mandate_nw_0002",
  created_at: "2026-12-22T22:45:02Z",
  rows: [
    {
      field_key: "mandate",
      field_label: "Mandate",
      previous_value: "Balanced · 15% cap · 10Y · US+DM",
      current_value: "Conservative · 10% cap · 10Y · US+DM",
      changed: true,
      delta_badge: "CHG",
    },
    {
      field_key: "stance",
      field_label: "Stance",
      previous_value: "Hold / Trim 40 sh (~$9.1k)",
      current_value: "CAP NOW · Trim AAPL + MSFT",
      changed: true,
      delta_badge: "CHG",
    },
    {
      field_key: "move",
      field_label: "Move",
      previous_value: "Sell 40 AAPL -> T-bill ladder",
      current_value: "−12.1 pts to 10% · ≈ $14,750",
      changed: true,
      delta_badge: "CHG",
    },
    {
      field_key: "window",
      field_label: "Window",
      previous_value: "Before Thursday print",
      current_value: "Before Thursday print",
      changed: false,
      delta_badge: null,
    },
    {
      field_key: "cap_breach",
      field_label: "Breach",
      previous_value: "+7.1 pts over 15% cap",
      current_value: "+12.1 pts over 10% cap",
      changed: true,
      delta_badge: "+5.0",
    },
    {
      field_key: "dissent",
      field_label: "Dissent",
      previous_value: "VIGIL: FY26 Services margin upside risk",
      current_value: "VIGIL: Tax drag on accelerated trim",
      changed: true,
      delta_badge: "CHG",
    },
  ],
};

const BRIEFINGS_V1_V2: readonly WireBriefingArtifact[] = [
  {
    artifact_id: "brief_nw_0001",
    room_id: "room_night_wire",
    kind: "briefing",
    revision: 1,
    created_at: "2026-12-22T22:41:09Z",
    title: "Hold the line on Apple — trim forty shares before the print.",
    lede: "Legacy v1 prose that must not be stacked raw when delta table is active.",
    version: 1,
    status: "superseded",
    contribution_ids: ["cnt_d1", "cnt_d2"],
    evidence_ids: ["evd_positions"],
  },
  {
    artifact_id: "brief_nw_0002",
    room_id: "room_night_wire",
    kind: "briefing",
    revision: 2,
    created_at: "2026-12-22T22:45:02Z",
    title: "Conservative 10% cap puts both AAPL and MSFT over limit.",
    lede: "Tighter 10% single-name cap requires immediate trim across AAPL and MSFT.",
    version: 2,
    status: "current",
    supersedes: "brief_nw_0001",
    contribution_ids: ["cnt_d3", "cnt_d4"],
    evidence_ids: ["evd_positions"],
  },
];

const VERDICTS_V1_V2: readonly WireVerdictArtifact[] = [
  {
    artifact_id: "verdict_nw_0001",
    room_id: "room_night_wire",
    kind: "verdict",
    revision: 1,
    created_at: "2026-12-22T22:41:09Z",
    verdict: "Hold & trim",
    verdict_code: "HOLD_TRIM",
    confidence_label: "High confidence",
    stance_label: "Hold / Trim 40 sh",
    move_summary: "Sell 40 AAPL -> T-bill ladder",
    window_label: "Before Thursday print",
    dissent: [],
    status: "superseded",
  },
  {
    artifact_id: "verdict_nw_0002",
    room_id: "room_night_wire",
    kind: "verdict",
    revision: 2,
    created_at: "2026-12-22T22:45:02Z",
    verdict: "Cap now",
    verdict_code: "CAP_NOW",
    confidence_label: "High confidence",
    stance_label: "CAP NOW",
    move_summary: "−12.1 pts to 10%",
    window_label: "Before Thursday print",
    dissent: [],
    status: "current",
  },
];

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("mentions.ts — token extraction, email exclusion & starter composition", () => {
  it("extracts @VIGIL and @macro_typo while ignoring email addresses like ops@example.test", () => {
    const prompt = "CC ops@example.test then ask @VIGIL and @macro_typo (also mailto:desk@example.test)";

    expect(extractRawMentionHandles(prompt)).toEqual(["@VIGIL", "@macro_typo"]);
    expect(extractMentionTokens(prompt)).toEqual(["vigil", "macro_typo"]);

    const analysis = analyzeMentionDraft(prompt, DESK_PARTICIPANTS);
    expect(analysis.deskConvened).toBe(false);
    expect(analysis.responders.map((bot) => bot.principal_id)).toEqual(["prn_vigil_bot"]);
    expect(analysis.unknownMentions).toEqual(["@macro_typo"]);
    expect(analysis.ambiguousMentions).toEqual([]);
  });

  it("does not trigger active autocomplete query inside an email address", () => {
    expect(findActiveMentionQuery("send to ops@example")).toBeNull();
    expect(findActiveMentionQuery("send to ops@")).toBeNull();
    expect(findActiveMentionQuery("ask @vi")).toEqual({
      query: "vi",
      startIndex: 4,
      endIndex: 7,
    });
    expect(findActiveMentionQuery("@")).toEqual({
      query: "",
      startIndex: 0,
      endIndex: 1,
    });
  });

  it("resolves @desk to full active bot roster with deskConvened=true", () => {
    const analysis = analyzeMentionDraft("@desk check AAPL exposure", DESK_PARTICIPANTS);
    expect(analysis.deskConvened).toBe(true);
    expect(analysis.responders.map((bot) => bot.callsign)).toEqual([
      "ATLAS",
      "MARA",
      "VIGIL",
      "QUILL",
      "LEDGER",
    ]);
    expect(analysis.unknownMentions).toEqual([]);
  });

  it("prepends addressing_hint without duplicating an already-present leading handle", () => {
    expect(
      composeStarterDraft({
        starter_id: "str_lot",
        label: "Lot check",
        prompt: "Rank AAPL lots by tax drag",
        action_mode: "populate_draft",
        addressing_hint: "@VIGIL",
      }),
    ).toBe("@VIGIL Rank AAPL lots by tax drag");

    expect(
      composeStarterDraft({
        starter_id: "str_lot_dup",
        label: "Lot check",
        prompt: "@VIGIL Rank AAPL lots by tax drag",
        action_mode: "populate_draft",
        addressing_hint: "@VIGIL",
      }),
    ).toBe("@VIGIL Rank AAPL lots by tax drag");
  });
});

describe("AskZone — @mention autocomplete, live RESPONDERS preview, Reply banner & editable starters", () => {
  it("keeps AskZone, mentions, BriefingHistoryBar and RebriefComparison free of direct fetch calls", () => {
    for (const relPath of [
      "src/nightwire/AskZone.tsx",
      "src/nightwire/mentions.ts",
      "src/nightwire/BriefingHistoryBar.tsx",
      "src/components/RebriefComparison.tsx",
    ]) {
      const source = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(source).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }
  });

  it("shows @VIGIL as responder and @macro_typo as ignored/unknown via local fallback and server preview without changing display filtering, and ignores ops@example.test", async () => {
    vi.useFakeTimers();
    const previewRequests: WireMessagePreviewRequest[] = [];
    const onPreviewAddressing = vi.fn(async (req: WireMessagePreviewRequest) => {
      previewRequests.push(req);
      return SERVER_PREVIEW_VIGIL_AND_TYPO;
    });
    const onClearFilter = vi.fn();
    const onSubmit = vi.fn();

    const { rerender } = render(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        onSubmit={onSubmit}
        onPreviewAddressing={onPreviewAddressing}
        previewDebounceMs={120}
        hasActiveFilter
        activeFilterLabel="MARA"
        activeDisplayFilterPrincipalIds={["prn_mara_bot"]}
        onClearFilter={onClearFilter}
      />,
    );

    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;

    // 1. Typing an email address alone must NOT trigger mention preview or autocomplete
    fireEvent.change(input, { target: { value: "Forward note to ops@example.test" } });
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(screen.queryByRole("status", { name: "Addressing preview" })).toBeNull();

    // 2. Typing `@VIGIL @macro_typo` immediately renders local fallback preview while debouncing
    fireEvent.change(input, {
      target: { value: "@VIGIL @macro_typo check AAPL lots (cc ops@example.test)" },
    });

    const previewStrip = screen.getByRole("status", { name: "Addressing preview" });
    expect(previewStrip.getAttribute("data-preview-source")).toBe("local-fallback");
    expect(previewStrip.getAttribute("data-display-filter-ignored")).toBe("true");
    expect(previewStrip.textContent).toContain("Replies from");
    expect(previewStrip.textContent).toContain("@VIGIL");
    expect(previewStrip.textContent).toContain("Unknown @macro_typo · ignored");
    expect(previewStrip.textContent).not.toContain("example.test");
    expect(previewStrip.textContent).toContain("Filter unchanged (MARA)");
    expect(onPreviewAddressing).not.toHaveBeenCalled();

    // 3. After debounce elapses, server preview resolves and updates source to "server"
    await act(async () => {
      await vi.advanceTimersByTimeAsync(120);
    });

    expect(onPreviewAddressing).toHaveBeenCalledTimes(1);
    expect(previewRequests[0]).toEqual({
      body: "@VIGIL @macro_typo check AAPL lots (cc ops@example.test)",
      parent_contribution_id: null,
      addressing: {
        mode: "explicit_selection",
        selected_principal_ids: ["prn_vigil_bot"],
        mention_handles: ["@VIGIL", "@macro_typo"],
      },
      active_display_filter_principal_ids: ["prn_mara_bot"],
    });
    expect(previewStrip.getAttribute("data-preview-source")).toBe("server");
    expect(previewStrip.textContent).toContain("@VIGIL");
    expect(previewStrip.textContent).toContain("Unknown @macro_typo · ignored");
    expect(onClearFilter).not.toHaveBeenCalled();

    // 4. Changing presentation-only display filter does NOT re-query preview or alter responders
    rerender(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        onSubmit={onSubmit}
        onPreviewAddressing={onPreviewAddressing}
        previewDebounceMs={120}
        hasActiveFilter={false}
        activeFilterLabel={null}
        activeDisplayFilterPrincipalIds={[]}
        onClearFilter={onClearFilter}
      />,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });

    expect(onPreviewAddressing).toHaveBeenCalledTimes(1);
    expect(previewStrip.textContent).toContain("@VIGIL");
    expect(previewStrip.textContent).toContain("Unknown @macro_typo · ignored");
    expect(previewStrip.textContent).toContain("Filter unchanged (ALL MESSAGES)");
  });

  it("opens accessible role=listbox autocomplete on `@` with keyboard navigation for `@desk` and `@VIGIL`", () => {
    const onSubmit = vi.fn();

    render(<AskZone participants={DESK_PARTICIPANTS} onSubmit={onSubmit} />);

    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    input.focus();

    // Typing `@` opens role="listbox" with @desk + active bots
    fireEvent.change(input, { target: { value: "@" } });
    const listbox = screen.getByRole("listbox", {
      name: "Mention a specialist or room desk",
    });
    const options = within(listbox).getAllByRole("option");
    expect(options.map((option) => option.getAttribute("data-pick-mention"))).toEqual([
      "@desk",
      "@ATLAS",
      "@MARA",
      "@VIGIL",
      "@QUILL",
      "@LEDGER",
    ]);
    expect(options[0]!.getAttribute("aria-selected")).toBe("true");

    // ArrowDown -> ArrowUp wraps back to @desk, Enter selects @desk and convenes full desk roster
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options[1]!.getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[0]!.getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(input, { key: "Enter" });

    expect(input.value).toBe("@desk ");
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(onSubmit).not.toHaveBeenCalled();

    const deskPreview = screen.getByRole("status", { name: "Addressing preview" });
    expect(deskPreview.getAttribute("data-desk-convened")).toBe("true");
    expect(deskPreview.textContent).toContain("@desk · thread and brief");
    expect(deskPreview.textContent).toContain("@ATLAS");
    expect(deskPreview.textContent).toContain("@MARA");
    expect(deskPreview.textContent).toContain("@VIGIL");
    expect(deskPreview.textContent).toContain("@QUILL");
    expect(deskPreview.textContent).toContain("@LEDGER");

    // Filtering `@vi` narrows to @VIGIL and Tab inserts `@VIGIL `
    fireEvent.change(input, { target: { value: "@vi" } });
    const filteredBox = screen.getByRole("listbox");
    const filteredOptions = within(filteredBox).getAllByRole("option");
    expect(filteredOptions).toHaveLength(1);
    expect(filteredOptions[0]!.getAttribute("data-pick-mention")).toBe("@VIGIL");

    fireEvent.keyDown(input, { key: "Tab" });
    expect(input.value).toBe("@VIGIL ");
    expect(screen.queryByRole("listbox")).toBeNull();

    // Escape closes open popover without wiping draft text
    fireEvent.change(input, { target: { value: "@VIGIL and @m" } });
    expect(screen.getByRole("listbox")).toBeTruthy();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(input.value).toBe("@VIGIL and @m");
  });

  it("validates server preview responses carrying unknown_mentions and convened_via_desk via useAddressingPreview", async () => {
    const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      expect(url).toBe("/api/v1/rooms/room_night_wire/messages/preview");
      expect(init?.method).toBe("POST");
      const parsed = JSON.parse(String(init?.body)) as WireMessagePreviewRequest;
      expect(parsed.addressing.desk_convened).toBe(true);
      return new Response(
        JSON.stringify({
          ...SERVER_PREVIEW_VIGIL_AND_TYPO,
          unknown_mentions: ["@macro_typo"],
          convened_via_desk: true,
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    });

    const { result } = renderHook(() =>
      useAddressingPreview({
        roomId: "room_night_wire",
        body: "@desk @macro_typo review AAPL earnings",
        addressing: {
          mode: "explicit_selection",
          mention_handles: ["@desk", "@macro_typo"],
          desk_convened: true,
        },
        rosterRevision: 3,
        policyRevision: 2,
        fetchImplementation: fetchMock,
      }),
    );

    await waitFor(() => {
      expect(result.current.preview).not.toBeNull();
    });
    expect(result.current.error).toBeNull();
    expect(result.current.preview?.unknown_mentions).toEqual(["@macro_typo"]);
    expect(result.current.preview?.convened_via_desk).toBe(true);
    expect(result.current.preview?.display_filter_ignored).toBe(true);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    // Controlled server preview renders directly inside AskZone
    render(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        previewResult={result.current.preview}
        onSubmit={vi.fn()}
      />,
    );

    const preview = screen.getByRole("status", { name: "Addressing preview" });
    expect(preview.getAttribute("data-preview-source")).toBe("server");
    expect(preview.getAttribute("data-desk-convened")).toBe("true");
    expect(preview.textContent).toContain("@desk · thread and brief");
    expect(preview.textContent).toContain("Unknown @macro_typo · ignored");
  });

  it("renders authoritative server preview verbatim without fabricating @desk or activeBotRoster when server returns convened_via_desk=false and empty responders (F1)", () => {
    const emptyServerPreview: WireMessagePreviewResult = {
      ...SERVER_PREVIEW_VIGIL_AND_TYPO,
      responders: [],
      unknown_mentions: [],
      ambiguous_mentions: [],
      convened_via_desk: false,
      estimated_bot_runs: 0,
    };

    const { rerender } = render(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        value="@desk check exposure"
        previewResult={emptyServerPreview}
        onSubmit={vi.fn()}
      />,
    );

    // Server said convened_via_desk=false and responders=[] -> must NOT fabricate @desk or activeBotRoster
    expect(screen.queryByRole("status", { name: "Addressing preview" })).toBeNull();

    // Even when visible via unknown_mentions, server fields remain verbatim
    rerender(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        value="@desk @typo check exposure"
        previewResult={{
          ...emptyServerPreview,
          unknown_mentions: ["@typo"],
        }}
        onSubmit={vi.fn()}
      />,
    );

    const preview = screen.getByRole("status", { name: "Addressing preview" });
    expect(preview.getAttribute("data-preview-source")).toBe("server");
    expect(preview.getAttribute("data-desk-convened")).toBe("false");
    expect(preview.querySelector("[data-desk-convened-chip]")).toBeNull();
    expect(preview.querySelectorAll("[data-responder-chip]")).toHaveLength(0);
    expect(preview.textContent).toContain("Unknown @typo · ignored");
  });

  it("clears stale server preview when disabled becomes true and ignores trailing-whitespace-only edits (F2)", async () => {
    vi.useFakeTimers();
    let resolveDeferred!: (res: WireMessagePreviewResult) => void;
    const onPreviewAddressing = vi
      .fn<(req: WireMessagePreviewRequest) => Promise<WireMessagePreviewResult>>()
      .mockResolvedValueOnce(SERVER_PREVIEW_VIGIL_AND_TYPO)
      .mockImplementationOnce(
        () =>
          new Promise<WireMessagePreviewResult>((resolve) => {
            resolveDeferred = resolve;
          }),
      );

    const { rerender } = render(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        onPreviewAddressing={onPreviewAddressing}
        previewDebounceMs={100}
        onSubmit={vi.fn()}
      />,
    );

    const input = screen.getByRole("textbox", { name: "Ask the desk" });
    fireEvent.change(input, { target: { value: "@VIGIL @macro_typo" } });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(onPreviewAddressing).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole("status", { name: "Addressing preview" }).getAttribute("data-preview-source"),
    ).toBe("server");

    // Trailing whitespace edit must NOT trigger a redundant preview fetch
    fireEvent.change(input, { target: { value: "@VIGIL @macro_typo   " } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150);
    });
    expect(onPreviewAddressing).toHaveBeenCalledTimes(1);

    // Trigger a second in-flight preview, then disable before it resolves
    fireEvent.change(input, { target: { value: "@VIGIL @macro_typo check" } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(onPreviewAddressing).toHaveBeenCalledTimes(2);

    rerender(
      <AskZone
        roomId="room_night_wire"
        participants={DESK_PARTICIPANTS}
        onPreviewAddressing={onPreviewAddressing}
        previewDebounceMs={100}
        disabled
        onSubmit={vi.fn()}
      />,
    );

    // Late resolution while disabled must be ignored and never restore stale server preview
    await act(async () => {
      resolveDeferred(SERVER_PREVIEW_VIGIL_AND_TYPO);
      await Promise.resolve();
    });
    expect(
      screen.getByRole("status", { name: "Addressing preview" }).getAttribute("data-preview-source"),
    ).toBe("local-fallback");
  });

  it("preserves cursorPosition and open @mention autocomplete when typing a new draft during an in-flight async submit (F3)", async () => {
    let resolveFirstSubmit!: (accepted: boolean) => void;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveFirstSubmit = resolve;
        }),
    );

    render(<AskZone participants={DESK_PARTICIPANTS} onSubmit={onSubmit} />);

    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    input.focus();

    fireEvent.change(input, { target: { value: "First question" } });
    fireEvent.submit(input.closest("form")!);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));

    // User begins typing a new draft with `@v` while first submit is still in flight
    fireEvent.change(input, { target: { value: "@v" } });
    expect(screen.getByRole("listbox")).toBeTruthy();

    // Prior submit resolves accepted=true -> must NOT wipe draft OR reset cursorPosition to 0
    await act(async () => {
      resolveFirstSubmit(true);
      await Promise.resolve();
    });

    expect(input.value).toBe("@v");
    const listbox = screen.getByRole("listbox");
    expect(within(listbox).getAllByRole("option")[0]!.getAttribute("data-pick-mention")).toBe(
      "@VIGIL",
    );

    // Pressing Enter inserts @VIGIL cleanly at preserved caret
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input.value).toBe("@VIGIL ");
  });

  it("renders ↳ Replying to banner, attaches parent_contribution_id on submit, and clears cleanly via × or Escape", async () => {
    const submitted: AskZoneSubmitPayload[] = [];
    const onSubmit = vi.fn((payload: AskZoneSubmitPayload) => {
      submitted.push(payload);
      return true;
    });
    const onClearReply = vi.fn();

    const { rerender } = render(
      <AskZone
        participants={DESK_PARTICIPANTS}
        replyTarget={{
          contribution_id: "cnt_vigil_004",
          author_name: "VIGIL",
          excerpt: "AAPL is 22.1% of your book ($92,400, +7.1 pts over cap).",
        }}
        onClearReply={onClearReply}
        onSubmit={onSubmit}
      />,
    );

    const banner = screen.getByRole("status", { name: "Replying to VIGIL" });
    expect(banner.textContent).toContain("↳ Replying to VIGIL:");
    expect(banner.textContent).toContain("AAPL is 22.1% of your book");

    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "@VIGIL confirm July lot holding period" } });
    fireEvent.submit(input.closest("form")!);

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(submitted[0]).toEqual({
      prompt: "@VIGIL confirm July lot holding period",
      starter_id: null,
      addressed_principal_ids: ["prn_vigil_bot"],
      parent_contribution_id: "cnt_vigil_004",
    });

    // Clicking × button invokes onClearReply
    fireEvent.click(within(banner).getByRole("button", { name: "Cancel reply" }));
    expect(onClearReply).toHaveBeenCalledTimes(1);

    // Pressing Escape also invokes onClearReply
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClearReply).toHaveBeenCalledTimes(2);

    // Rerendering with null clears banner cleanly
    rerender(
      <AskZone
        participants={DESK_PARTICIPANTS}
        replyTarget={null}
        onClearReply={onClearReply}
        onSubmit={onSubmit}
      />,
    );
    expect(screen.queryByRole("status", { name: /Replying to/ })).toBeNull();
  });

  it("honors action_mode='populate_draft' without auto-submitting (focusing input with addressing_hint) and action_mode='submit' by submitting directly", async () => {
    const submitted: AskZoneSubmitPayload[] = [];
    const onSubmit = vi.fn((payload: AskZoneSubmitPayload) => {
      submitted.push(payload);
      return true;
    });

    const starters: readonly WireStarterPrompt[] = [
      {
        starter_id: "str_shared_lots",
        label: "Lot check",
        prompt: "Rank AAPL lots by short-term vs long-term gain",
        action_mode: "populate_draft",
        addressing_hint: "@VIGIL",
      },
      {
        starter_id: "str_personal_drift",
        label: "Portfolio drift",
        prompt: "Where has the book drifted most from mandate?",
        action_mode: "submit",
        addressing_hint: "@desk",
      },
    ];

    render(
      <AskZone
        starters={starters}
        participants={DESK_PARTICIPANTS}
        onSubmit={onSubmit}
      />,
    );

    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    const populateChip = screen.getByRole("button", { name: /EDIT · Lot check/i });
    const submitChip = screen.getByRole("button", { name: "Portfolio drift" });

    expect(populateChip.getAttribute("data-action-mode")).toBe("populate_draft");
    expect(submitChip.getAttribute("data-action-mode")).toBe("submit");

    // Shared-room populate_draft starter fills composer with addressing_hint and focuses input WITHOUT submitting
    fireEvent.click(populateChip);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(input.value).toBe("@VIGIL Rank AAPL lots by short-term vs long-term gain");
    expect(document.activeElement).toBe(input);

    // Responder preview updates automatically from the populated draft
    expect(screen.getByRole("status", { name: "Addressing preview" }).textContent).toContain(
      "@VIGIL",
    );

    // Shift+Click on a submit starter populates draft for editing instead of submitting
    fireEvent.click(submitChip, { shiftKey: true });
    expect(onSubmit).not.toHaveBeenCalled();
    expect(input.value).toBe("@desk Where has the book drifted most from mandate?");

    // Plain click on action_mode="submit" starter submits directly
    fireEvent.click(submitChip);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(submitted[0]).toEqual({
      prompt: "@desk Where has the book drifted most from mandate?",
      starter_id: "str_personal_drift",
      addressed_principal_ids: [
        "prn_atlas_bot",
        "prn_mara_bot",
        "prn_vigil_bot",
        "prn_quill_bot",
        "prn_ledger_bot",
      ],
      desk_convened: true,
    });
  });

  it("prioritizes explicit roomPolicyMode over starter action_mode for footer hint copy (F7)", () => {
    render(
      <AskZone
        roomPolicyMode="personal"
        starters={[
          {
            starter_id: "str_edit",
            label: "Lot check",
            prompt: "Check lots",
            action_mode: "populate_draft",
          },
        ]}
        participants={DESK_PARTICIPANTS}
        onSubmit={vi.fn()}
      />,
    );

    expect(screen.getByText("Personal desk: @desk convenes thread + Brief")).toBeTruthy();
  });
});

describe("RebriefComparison & BriefingHistoryBar — row-aligned v1 -> v2 delta table", () => {
  it("renders all server-computed RebriefComparisonSummary rows verbatim with tabular-nums and delta_badge pills (zero client math)", () => {
    render(<RebriefDeltaTable summary={REBRIEF_COMPARISON_V1_V2} />);

    const table = screen.getByRole("table", {
      name: "Mandate re-brief delta v1 to v2",
    });
    expect(table.style.fontVariantNumeric).toBe("tabular-nums");

    // Column headers reflect preserved v1 and re-briefed v2
    const headers = within(table).getAllByRole("columnheader");
    expect(headers.map((h) => h.textContent)).toEqual([
      "Field",
      "Previous · v1",
      "Revised · v2",
      "Change",
    ]);

    // Every schema field_key renders verbatim from server payload
    const breachRow = table.querySelector('tr[data-delta-field="cap_breach"]')!;
    expect(breachRow.getAttribute("data-delta-changed")).toBe("true");
    expect(breachRow.textContent).toContain("+7.1 pts over 15% cap");
    expect(breachRow.textContent).toContain("+12.1 pts over 10% cap");
    expect(breachRow.querySelector('[data-delta-badge="+5.0"]')?.textContent).toBe("+5.0");

    const windowRow = table.querySelector('tr[data-delta-field="window"]')!;
    expect(windowRow.getAttribute("data-delta-changed")).toBe("false");
    expect(windowRow.querySelector("[data-delta-badge]")).toBeNull();
    expect(windowRow.textContent).toContain("—");

    const dissentRow = table.querySelector('tr[data-delta-field="dissent"]')!;
    expect(dissentRow.getAttribute("data-delta-changed")).toBe("true");
    expect(dissentRow.textContent).toContain("Tax drag on accelerated trim");
  });

  it("preserves v1 and v2 version pills in BriefingHistoryBar and displays row-aligned RebriefComparison Δ table without stacking raw old prose", () => {
    const onSelectBriefing = vi.fn();

    const { rerender } = render(
      <BriefingHistoryBar
        briefings={BRIEFINGS_V1_V2}
        selectedBriefingId="brief_nw_0002"
        onSelectBriefing={onSelectBriefing}
        verdicts={VERDICTS_V1_V2}
        rebriefComparisons={[REBRIEF_COMPARISON_V1_V2]}
      />,
    );

    const historyBar = screen.getByRole("region", { name: "Briefing version history" });
    expect(historyBar.getAttribute("data-has-delta-summary")).toBe("true");
    expect(within(historyBar).getByRole("button", { name: /changes from v1 to v2/ })).toBeTruthy();

    // Both v2 (active) and v1 (preserved) pills are selectable
    const v2Pill = within(historyBar).getByRole("button", { name: "Version 2 · current" });
    const v1Pill = within(historyBar).getByRole("button", { name: "Version 1" });
    expect(v2Pill.getAttribute("aria-pressed")).toBe("true");
    expect(v1Pill.getAttribute("aria-pressed")).toBe("false");

    // Row-aligned delta table renders by default on v2 without stacking raw v1 prose
    const deltaRegion = within(historyBar).getByRole("region", {
      name: "Re-brief delta v1 to v2",
    });
    expect(
      within(deltaRegion).getByRole("table", { name: "Mandate re-brief delta v1 to v2" }),
    ).toBeTruthy();
    expect(deltaRegion.textContent).toContain("Conservative · 10% cap · 10Y · US+DM");
    expect(deltaRegion.textContent).toContain("+5.0");
    expect(deltaRegion.textContent).not.toContain(
      "Legacy v1 prose that must not be stacked raw when delta table is active.",
    );

    // Toggle delta table closed and back open
    const toggleBtn = within(historyBar).getByRole("button", { name: "Hide changes from v1 to v2" });
    fireEvent.click(toggleBtn);
    expect(within(historyBar).queryByRole("table")).toBeNull();

    fireEvent.click(within(historyBar).getByRole("button", { name: "Show changes from v1 to v2" }));
    expect(within(historyBar).getByRole("table")).toBeTruthy();

    // Selecting v1 invokes callback and preserves v1 cleanly with Return to current (v2)
    fireEvent.click(v1Pill);
    expect(onSelectBriefing).toHaveBeenCalledWith("brief_nw_0001");

    rerender(
      <BriefingHistoryBar
        briefings={BRIEFINGS_V1_V2}
        selectedBriefingId="brief_nw_0001"
        onSelectBriefing={onSelectBriefing}
        verdicts={VERDICTS_V1_V2}
        rebriefComparisons={[REBRIEF_COMPARISON_V1_V2]}
      />,
    );

    expect(
      within(historyBar).getByRole("button", { name: "Version 1" }).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(
      within(historyBar).getByRole("button", { name: /Return to current \(v2\)/ }),
    ).toBeTruthy();
  });

  it("renders RebriefComparison cleanly with deltaSummary alone or with mandateVersions present and syntheses empty (F5)", () => {
    const { rerender } = render(
      <RebriefComparison
        mandateVersions={[]}
        syntheses={[]}
        deltaSummary={REBRIEF_COMPARISON_V1_V2}
      />,
    );

    const container = screen.getByTestId("rebrief-comparison");
    expect(within(container).getByRole("table")).toBeTruthy();
    expect(container.textContent).toContain("CAP NOW · Trim AAPL + MSFT");

    // When mandateVersions is non-empty and syntheses is empty, deltaSummary must still render
    rerender(
      <RebriefComparison
        mandateVersions={[
          {
            artifact_id: "mandate_nw_0002",
            version: 2,
            revision: 2,
            status: "current",
            risk_band: "conservative",
            summary: "Conservative · 10% cap · 10Y · US+DM",
            changed_fields: ["risk_band"],
            created_at: "2026-12-22T22:45:00Z",
          },
        ]}
        syntheses={[]}
        deltaSummary={REBRIEF_COMPARISON_V1_V2}
      />,
    );

    expect(
      within(screen.getByTestId("rebrief-comparison")).getByRole("table", {
        name: "Mandate re-brief delta v1 to v2",
      }),
    ).toBeTruthy();
  });

  it("handles 3-briefing history (v1, v2, v3) with only v1->v2 comparison without misattributing v1->v2 to v3 and derives preserved version from matchedComparison (F4)", () => {
    const briefingsV1ToV3: readonly WireBriefingArtifact[] = [
      ...BRIEFINGS_V1_V2.map((item) => ({ ...item, status: "superseded" as const })),
      {
        artifact_id: "brief_nw_0003",
        room_id: "room_night_wire",
        kind: "briefing",
        revision: 3,
        created_at: "2026-12-22T22:50:00Z",
        title: "Active 22% cap restores AAPL headroom.",
        lede: "Active mandate increases single-name limit to 22%.",
        version: 3,
        status: "current",
        supersedes: "brief_nw_0002",
        contribution_ids: ["cnt_d5"],
        evidence_ids: ["evd_positions"],
      },
    ];

    const onSelectBriefing = vi.fn();

    const { rerender } = render(
      <BriefingHistoryBar
        briefings={briefingsV1ToV3}
        selectedBriefingId="brief_nw_0003"
        onSelectBriefing={onSelectBriefing}
        verdicts={VERDICTS_V1_V2}
        rebriefComparisons={[REBRIEF_COMPARISON_V1_V2]}
      />,
    );

    const historyBar = screen.getByRole("region", { name: "Briefing version history" });
    // On v3 (no v2->v3 comparison exists), must NOT misattribute v1->v2 delta table
    expect(historyBar.getAttribute("data-has-delta-summary")).toBe("false");
    expect(within(historyBar).getByRole("button", { name: "Version 3 · current" }).getAttribute("aria-pressed")).toBe("true");
    expect(within(historyBar).queryByRole("table")).toBeNull();
    expect(within(historyBar).getByRole("button", { name: "Compare v2" })).toBeTruthy();

    // On v2 (which matches v1->v2 comparison), the toggle must announce the supplied pair
    rerender(
      <BriefingHistoryBar
        briefings={briefingsV1ToV3}
        selectedBriefingId="brief_nw_0002"
        onSelectBriefing={onSelectBriefing}
        verdicts={VERDICTS_V1_V2}
        rebriefComparisons={[REBRIEF_COMPARISON_V1_V2]}
      />,
    );

    expect(historyBar.getAttribute("data-has-delta-summary")).toBe("true");
    expect(within(historyBar).getByRole("button", { name: /changes from v1 to v2/ })).toBeTruthy();
    expect(within(historyBar).queryByRole("button", { name: /changes from v2 to v3/ })).toBeNull();
    expect(within(historyBar).getByRole("button", { name: "Show changes from v1 to v2" })).toBeTruthy();

    // Viewing v1 with v1->v2 comparison resolves missing provenance from paired v2 (NOT v3)
    const briefingsWithMissingEvidence: readonly WireBriefingArtifact[] = [
      briefingsV1ToV3[0]!,
      { ...briefingsV1ToV3[1]!, evidence_ids: ["evd_positions", "evd_missing_v2"] },
      { ...briefingsV1ToV3[2]!, evidence_ids: ["evd_positions", "evd_missing_v3"] },
    ];
    rerender(
      <BriefingHistoryBar
        briefings={briefingsWithMissingEvidence}
        selectedBriefingId="brief_nw_0001"
        onSelectBriefing={onSelectBriefing}
        verdicts={VERDICTS_V1_V2}
        evidence={[
          {
            evidence_id: "evd_positions",
            room_id: "room_night_wire",
            source_name: "LOCAL · POSITIONS",
            source_kind: "portfolio",
            title: "Positions snapshot",
            locator: "positions",
            excerpt: "AAPL 22.1%",
            observation_time: "2026-12-22T22:40:00Z",
            retrieved_at: "2026-12-22T22:40:00Z",
          },
        ]}
        rebriefComparisons={[REBRIEF_COMPARISON_V1_V2]}
      />,
    );

    fireEvent.click(within(historyBar).getByRole("button", { name: "Show changes from v1 to v2" }));
    const deltaV1V2Region = within(historyBar).getByRole("region", {
      name: "Re-brief delta v1 to v2",
    });
    expect(deltaV1V2Region.textContent).toContain("Missing source · evd_missing_v2");
    expect(deltaV1V2Region.textContent).not.toContain("evd_missing_v3");
  });
});
