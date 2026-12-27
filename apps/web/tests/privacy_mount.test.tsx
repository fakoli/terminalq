import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import goldenMemories from "../../../contracts/examples/memories.json";
import nightWireSnapshotRaw from "../../../contracts/examples/night-wire-snapshot.json";
import goldenPreferences from "../../../contracts/examples/preferences.json";
import baselineRoomSnapshotRaw from "../../../contracts/examples/room-snapshot.json";
import goldenSession from "../../../contracts/examples/session.json";
import { App } from "../src/App";
import type { RoomSnapshot } from "../src/hooks/useLastRoom";
import { TerminalQApp, TerminalQAppView } from "../src/TerminalQApp";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": contentType,
      "Cache-Control": "no-store",
    },
  });
}

function createControlledSseResponse(): {
  readonly response: Response;
  readonly close: () => void;
} {
  let streamController: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      streamController = controller;
    },
  });
  const response = new Response(stream, {
    status: 200,
    headers: { "Content-Type": "text/event-stream" },
  });
  return {
    response,
    close() {
      try {
        streamController?.close();
      } catch {
        // Stream already closed.
      }
    },
  };
}

function makeBotSummary(roomId: string) {
  return {
    bot_id: "bot_vigil",
    principal_id: "prn_vigil_bot",
    status: "active",
    current_version: 2,
    revision: 3,
    definition: {
      bot_id: "bot_vigil",
      version: 2,
      operator_principal_id: "prn_owner_human",
      display_name: "Vigil",
      role: "risk officer",
      instructions_summary: "Audits single-name concentration and tax-lot drag.",
      instructions_digest: "a".repeat(64),
      harness_id: "harness_local",
      model_selection: {
        provider_alias: "anvil",
        model_id: "llm.primary",
      },
      declared_capabilities: ["read_room_context", "inspect_portfolio"],
      required_tools: ["connector.brokerage_lots.read_tax_basis"],
      processing_policy: {
        default_destination: { kind: "local", endpoint_id: "anvil-local-router" },
        allowed_local_endpoints: ["anvil-local-router"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      created_at: "2026-12-22T22:00:00Z",
    },
    effective_permissions: {
      room_id: roomId,
      policy_revision: 4,
      granted_capabilities: ["read_room_context", "inspect_portfolio"],
      denied_capabilities: ["delegate_handoff"],
      allowed_tool_ids: ["connector.brokerage_lots.read_tax_basis"],
      effective_processing_policy: {
        default_destination: { kind: "local", endpoint_id: "anvil-local-router" },
        allowed_local_endpoints: ["anvil-local-router"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      personal_resource_access_granted: true,
      private_publish_permission_granted: false,
    },
    updated_at: "2026-12-22T22:40:00Z",
  };
}

function makePendingApproval(roomId: string) {
  return {
    approval_id: "apr_tax_lot_01",
    room_id: roomId,
    turn_id: "trn_desk_01",
    run_id: "run_vigil_01",
    tool_call_id: "tc_tax_lot_01",
    requester_bot_id: "bot_vigil",
    requester_bot_version: 2,
    requester_display_name: "Vigil",
    owner_principal_id: "prn_owner_human",
    status: "pending",
    revision: 1,
    action_summary: "Read AAPL tax-lot cost basis",
    affected_resource_summary: "AAPL brokerage lots (read-only)",
    binding: {
      binding_ref: "bnd_tax_lot_01",
      tool_id: "connector.brokerage_lots.read_tax_basis",
      tool_version: "1.0.0",
      canonical_args_digest: "b".repeat(64),
      target_resource_id: "res_lots_aapl",
      acting_principal_id: "prn_owner_human",
      disclosure_audience: {
        kind: "owner_only",
        room_id: roomId,
      },
      destination: {
        kind: "local",
        endpoint_id: "anvil-local-router",
      },
      policy_revision: 4,
      max_uses: 1,
      expires_at: "2026-12-27T23:00:00Z",
    },
    purpose: "Inspect AAPL tax-lot cost basis for trim estimate.",
    safe_input_summary: "symbol=AAPL action=read_tax_basis",
    uses_consumed: 0,
    requested_at: "2026-12-22T22:42:00Z",
    updated_at: "2026-12-22T22:42:00Z",
  };
}

function makeGeneralRoomSnapshot() {
  return {
    room: {
      room_id: "room_war_room",
      title: "NVDA Print War-Room",
      profile: "general",
      owner_principal_id: "prn_owner_human",
      revision: 12,
      created_at: "2026-12-22T20:00:00Z",
    },
    mode: "synthetic",
    synthetic: true,
    revision: 12,
    watermark: {
      event_seq: 21,
      captured_at: "2026-12-22T22:43:00Z",
    },
    participants: [
      {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        handle: "@owner",
        role: "owner",
        specialty: null,
        status: "active",
        joined_at: "2026-12-22T20:00:00Z",
      },
      {
        principal_id: "prn_vigil_bot",
        kind: "bot",
        display_name: "Vigil",
        handle: "@risk",
        role: "bot",
        specialty: "risk officer",
        status: "active",
        joined_at: "2026-12-22T20:01:00Z",
      },
    ],
    contributions: [
      {
        contribution_id: "ctb_war_0001",
        room_id: "room_war_room",
        order: 1,
        author: {
          principal_id: "prn_owner_human",
          kind: "human",
          display_name: "Demo Owner",
          handle: "@owner",
        },
        kind: "message",
        title: "NVDA margin check",
        summary: "Let's check NVDA gross margin guidance before the print.",
        body: "Let's check NVDA gross margin guidance before the print.",
        status: "filed",
        stance: null,
        revision: 1,
        created_at: "2026-12-22T22:10:00Z",
        evidence_ids: [],
      },
    ],
    artifacts: [],
    evidence: [],
    counts: {
      participants: 2,
      human_participants: 1,
      bot_participants: 1,
      contributions: 1,
      messages: 1,
      dispatches: 0,
      syntheses: 0,
      evidence_items: 0,
      dissent_items: 0,
    },
    generated_at: "2026-12-22T22:43:00Z",
  };
}

function makeRoomDetail(
  roomId: string,
  title: string,
  profile: "night_wire" | "general",
  revision: number,
) {
  return {
    room: {
      room_id: roomId,
      title,
      profile,
      owner_principal_id: "prn_owner_human",
      revision,
      created_at: "2026-12-22T20:00:00Z",
      room_role: "owner",
      purpose: `${title} workspace`,
    },
    policy: {
      room_kind: "persistent",
      room_status: "active",
      reply_policy: {
        mode: profile === "night_wire" ? "coordinator_opt_in" : "explicit_only",
        coordinator_principal_id: null,
        allow_broadcast: true,
        allow_handoffs: true,
      },
      execution_limits: {
        max_bot_replies_per_message: 5,
        max_handoff_hops: 1,
        max_runs_per_turn: 5,
        max_tool_calls_per_turn: 10,
        token_budget_per_turn: 32000,
        run_timeout_seconds: 60,
      },
      policy_revision: 4,
      roster_revision: 2,
      expires_at: null,
      archived_at: null,
    },
    members: [
      {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        handle: "@owner",
        room_role: "owner",
        status: "active",
        history_visible_from_seq: 0,
        joined_at: "2026-12-22T20:00:00Z",
        removed_at: null,
        specialty: null,
      },
      {
        principal_id: "prn_vigil_bot",
        kind: "bot",
        display_name: "Vigil",
        handle: "@risk",
        room_role: "member",
        status: "active",
        history_visible_from_seq: 0,
        joined_at: "2026-12-22T20:01:00Z",
        removed_at: null,
        specialty: "risk officer",
        availability_status: "available",
        availability_label: "Ready",
      },
    ],
    unread: {
      room_id: roomId,
      principal_id: "prn_owner_human",
      last_read_seq: 0,
      reading_position_contribution_id: null,
      revision: 1,
      unread_counts: {
        unread_replies: 0,
        unread_mentions: 0,
        unread_approvals: 0,
      },
      updated_at: "2026-12-22T22:40:00Z",
    },
    updated_at: "2026-12-22T22:40:00Z",
  };
}

function makeRoomPrivacyPolicy(roomId: string, policyVersion = 2) {
  return {
    room_id: roomId,
    room_kind: "persistent",
    policy_version: policyVersion,
    memory_capture_mode: "suggest_only",
    memory_recall_enabled: true,
    allow_service_invocations: true,
    allowed_service_providers: ["portfolio", "market_data"],
    default_disclosure_requires_approval: true,
    local_only_processing: true,
    paid_ai_disabled_in_v1: true,
    updated_by_principal_id: "prn_owner_human",
    updated_at: "2026-12-26T06:00:00Z",
  };
}

function assertTablistIntegrity(container: HTMLElement): void {
  const tablists = container.querySelectorAll('[role="tablist"]');
  expect(tablists.length).toBeGreaterThan(0);
  for (const tablist of tablists) {
    for (const child of Array.from(tablist.children)) {
      expect(child.getAttribute("role")).toBe("tab");
      const controls = child.getAttribute("aria-controls");
      if (controls) {
        const panel = container.querySelector(`#${CSS.escape(controls)}`);
        expect(panel, `Missing tabpanel #${controls}`).not.toBeNull();
        expect(panel!.getAttribute("role")).toBe("tabpanel");
      }
    }
  }
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("T1001: Visible masthead Privacy control and mounted Rooms shell", () => {
  it("removes TOGGLE_HIDDEN_STYLE and off-screen -9999px privacy button hiding from App and AppPrivacyController", () => {
    const appSource = readFileSync(resolve(WEB_ROOT, "src/App.tsx"), "utf8");
    const controllerSource = readFileSync(
      resolve(WEB_ROOT, "src/AppPrivacyController.tsx"),
      "utf8",
    );

    for (const [name, source] of [
      ["src/App.tsx", appSource],
      ["src/AppPrivacyController.tsx", controllerSource],
    ] as const) {
      expect(source, `${name} must not contain TOGGLE_HIDDEN_STYLE`).not.toContain(
        "TOGGLE_HIDDEN_STYLE",
      );
      expect(source, `${name} must not hide privacy toggle at -9999px`).not.toContain("-9999px");
      expect(source, `${name} must not hardcode room_night_wire`).not.toContain("room_night_wire");
    }
  });

  it("mounts visible masthead PRIVACY [N], 4 room-scoped tabs, Escape focus restoration, dual-mode DESK/ROOMS rail, split SPEC -> BOT SPEC inspector, and room switching into RoomsWorkspaceLayout", async () => {
    const sseStreams: Array<{ readonly close: () => void }> = [];
    const privacyPolicyRequests: string[] = [];
    const generalSnapshotBase = makeGeneralRoomSnapshot();
    const generalSnapshot = {
      ...generalSnapshotBase,
      participants: [
        ...generalSnapshotBase.participants,
        {
          principal_id: "prn_atlas_bot",
          kind: "bot" as const,
          display_name: "Atlas",
          handle: "@atlas",
          role: "bot" as const,
          specialty: "desk chief",
          status: "active" as const,
          joined_at: "2026-12-22T20:01:30Z",
        },
      ],
    };

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 8,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 6,
                contribution_count: 6,
                last_selected: true,
                updated_at: "2026-12-22T22:42:11Z",
                unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 1 },
              },
              {
                room_id: "room_war_room",
                title: "NVDA Print War-Room",
                profile: "general",
                revision: 12,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 2,
                contribution_count: 1,
                last_selected: false,
                updated_at: "2026-12-22T22:43:00Z",
                unread_counts: { unread_replies: 1, unread_mentions: 0, unread_approvals: 0 },
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.endsWith("/rooms/room_war_room/snapshot")) {
        return jsonResponse(generalSnapshot, 200);
      }
      if (url.endsWith("/rooms/room_night_wire")) {
        return jsonResponse(makeRoomDetail("room_night_wire", "Night Wire", "night_wire", 8), 200);
      }
      if (url.endsWith("/rooms/room_war_room")) {
        return jsonResponse(
          makeRoomDetail("room_war_room", "NVDA Print War-Room", "general", 12),
          200,
        );
      }
      if (url.includes("/draft")) {
        return jsonResponse({ draft: null }, 200);
      }
      if (url.includes("/presence")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse(
          {
            room_id: roomId,
            durable: false,
            human_presence: [],
            bot_availability: [],
            captured_at: "2026-12-22T22:42:11Z",
          },
          200,
        );
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.includes("/bots")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse({ items: [makeBotSummary(roomId)] }, 200);
      }
      if (url.includes("/runs")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse({ room_id: roomId, items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: roomId === "room_night_wire" ? [makePendingApproval(roomId)] : [],
          },
          200,
        );
      }
      if (url.includes("/me/services")) {
        return jsonResponse(
          { principal_id: "prn_owner_human", items: [], next_cursor: null, total: 0 },
          200,
        );
      }
      if (url.includes("/me/disclosures")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            pending_count: 0,
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/memories/suggestions")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            pending_count: 0,
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/memories")) {
        return jsonResponse(goldenMemories, 200);
      }
      if (url.includes("/me/deletions")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            outstanding_count: 0,
            completed_count: 0,
            backup_retention_days: 14,
            backup_retention_notice: "Encrypted local backups follow a 14-day rolling window.",
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/privacy-policy")) {
        privacyPolicyRequests.push(url);
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse(makeRoomPrivacyPolicy(roomId, roomId === "room_war_room" ? 5 : 2), 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    const { container } = render(<App productName="TerminalQ" />);

    // 1. Ready Night Wire workspace with visible masthead PRIVACY [1] button inside <header>
    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
      expect(screen.getByTestId("masthead-privacy-count").textContent).toBe("1");
    });

    const mastheadPrivacyBtn = screen.getByTestId("masthead-privacy-button");
    expect(mastheadPrivacyBtn.closest("header")).not.toBeNull();
    expect(mastheadPrivacyBtn.textContent).toContain("PRIVACY");
    expect(mastheadPrivacyBtn.style.left).not.toBe("-9999px");

    // 2. Dual-mode left rail (DESK · 5 / ROOMS · 2) + external + NEW button + split SPEC trigger
    const deskTab = screen.getByRole("tab", { name: /DESK · 5/i });
    const roomsTab = screen.getByRole("tab", { name: /ROOMS · 2/i });
    const newRoomBtn = screen.getByTestId("rail-new-room-button");
    expect(deskTab.closest('[role="tablist"]')).not.toBeNull();
    expect(roomsTab.closest('[role="tablist"]')).not.toBeNull();
    expect(newRoomBtn.closest('[role="tablist"]')).toBeNull();
    assertTablistIntegrity(container);

    // Clicking split SPEC opens right-rail BOT SPEC inspector WITHOUT changing chat filter!
    const allDispatchesBtn = screen.getByRole("button", { name: /ALL DISPATCHES/i });
    expect(allDispatchesBtn.getAttribute("aria-pressed")).toBe("true");
    const vigilSpecBtn = screen.getByRole("button", { name: "Inspect VIGIL bot spec" });
    fireEvent.click(vigilSpecBtn);

    const botSpecPanel = await screen.findByTestId("nightwire-bot-spec-panel");
    expect(within(botSpecPanel).getByText("connector.brokerage_lots.read_tax_basis")).toBeTruthy();
    expect(
      within(botSpecPanel).getByText("connector.brokerage_lots.read_tax_basis").style.overflowWrap,
    ).toBe("anywhere");
    expect(allDispatchesBtn.getAttribute("aria-pressed")).toBe("true");

    // Clicking + NEW opens RoomCreateDialog
    fireEvent.click(newRoomBtn);
    expect(screen.getByRole("dialog", { name: /Create Room/i })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog", { name: /Create Room/i })).toBeNull();

    // 3. Clicking masthead PRIVACY opens drawer scoped to live room_night_wire · REV 8 with all 4 tabs
    fireEvent.click(mastheadPrivacyBtn);
    const drawer = await screen.findByTestId("privacy-drawer");
    expect(drawer.getAttribute("data-scoped-room-id")).toBe("room_night_wire");
    expect(drawer.getAttribute("data-scoped-room-revision")).toBe("8");
    expect(screen.getByTestId("privacy-scope-banner").textContent).toContain("NIGHT WIRE");
    expect(screen.getByTestId("privacy-scope-banner").textContent).toContain("room_night_wire");
    expect(screen.getByTestId("privacy-scope-banner").textContent).toContain("REV 8");

    expect(screen.getByRole("tab", { name: /^SERVICES/i })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^MEMORY/i })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^ROOM PRIVACY/i })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^EXPORTS & PURGE/i })).toBeTruthy();
    assertTablistIntegrity(container);

    // Navigate all 4 tabs cleanly
    fireEvent.click(screen.getByRole("tab", { name: /^MEMORY/i }));
    await waitFor(() => expect(screen.getByTestId("memory-panel")).toBeTruthy());

    fireEvent.click(screen.getByRole("tab", { name: /^ROOM PRIVACY/i }));
    await waitFor(() => {
      expect(screen.getByTestId("room-privacy-section").textContent).toContain("room_night_wire");
      expect(screen.getByTestId("disclosures-section")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("tab", { name: /^EXPORTS & PURGE/i }));
    await waitFor(() => {
      expect(screen.getByTestId("privacy-exports-section")).toBeTruthy();
      expect(screen.getByTestId("deletion-status-panel")).toBeTruthy();
    });

    // Escape closes drawer and returns focus cleanly to the visible masthead PRIVACY trigger
    fireEvent.keyDown(drawer, { key: "Escape" });
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    expect(document.activeElement).toBe(mastheadPrivacyBtn);

    // 4. Switch to ROOMS tab and open general room -> mounts RoomsWorkspaceLayout & updates PRIVACY scope to room_war_room · REV 12
    fireEvent.click(roomsTab);
    const warRoomBtn = await screen.findByRole("button", { name: /NVDA Print War-Room/i });
    fireEvent.click(warRoomBtn);

    const roomsLayout = await screen.findByTestId("rooms-workspace-layout");
    expect(roomsLayout.getAttribute("data-room-profile")).toBe("general");
    await waitFor(() => {
      expect(
        screen.getByText("Let's check NVDA gross margin guidance before the print."),
      ).toBeTruthy();
    });

    const warRoomPrivacyBtn = screen.getByTestId("masthead-privacy-button");
    expect(warRoomPrivacyBtn.closest("header")).not.toBeNull();
    fireEvent.click(warRoomPrivacyBtn);

    const warRoomDrawer = await screen.findByTestId("privacy-drawer");
    await waitFor(() => {
      expect(warRoomDrawer.getAttribute("data-scoped-room-id")).toBe("room_war_room");
      expect(warRoomDrawer.getAttribute("data-scoped-room-revision")).toBe("12");
      expect(screen.getByTestId("privacy-scope-banner").textContent).toContain(
        "NVDA PRINT WAR-ROOM",
      );
      expect(screen.getByTestId("privacy-scope-banner").textContent).toContain("REV 12");
    });
    expect(privacyPolicyRequests.some((u) => u.includes("/rooms/room_night_wire/privacy-policy"))).toBe(
      true,
    );
    expect(privacyPolicyRequests.some((u) => u.includes("/rooms/room_war_room/privacy-policy"))).toBe(
      true,
    );

    fireEvent.keyDown(warRoomDrawer, { key: "Escape" });
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    expect(document.activeElement).toBe(warRoomPrivacyBtn);

    // 5. Inside RoomsWorkspaceLayout, split SPEC opens RoomInspector BOT SPEC tab without altering chat filter
    const warSpecBtn = screen.getByRole("button", { name: "Inspect Vigil bot spec" });
    fireEvent.click(warSpecBtn);
    const roomsBotSpecPanel = await screen.findByTestId("inspector-bot-spec-panel");
    expect(
      within(roomsBotSpecPanel).getByText("connector.brokerage_lots.read_tax_basis"),
    ).toBeTruthy();
    expect(
      within(roomsBotSpecPanel).getByText("connector.brokerage_lots.read_tax_basis").style
        .overflowWrap,
    ).toBe("anywhere");

    // 6. Close button restores focus cleanly to masthead PRIVACY trigger
    fireEvent.click(warRoomPrivacyBtn);
    await screen.findByTestId("privacy-drawer");
    fireEvent.click(screen.getByTestId("privacy-drawer-close"));
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    expect(document.activeElement).toBe(warRoomPrivacyBtn);

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("propagates 401/403 authorization loss across privacy and room hooks and immediately clears sensitive state", async () => {
    const onAuthLost = vi.fn();
    const sseStreams: Array<{ readonly close: () => void }> = [];

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 8,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 6,
                contribution_count: 6,
                last_selected: true,
                updated_at: "2026-12-22T22:42:11Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.endsWith("/rooms/room_night_wire")) {
        return jsonResponse(makeRoomDetail("room_night_wire", "Night Wire", "night_wire", 8), 200);
      }
      if (url.includes("/draft")) {
        return jsonResponse({ draft: null }, 200);
      }
      if (url.includes("/presence")) {
        return jsonResponse(
          {
            room_id: "room_night_wire",
            durable: false,
            human_presence: [],
            bot_availability: [],
            captured_at: "2026-12-22T22:42:11Z",
          },
          200,
        );
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.includes("/bots")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/runs")) {
        return jsonResponse({ room_id: "room_night_wire", items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [makePendingApproval("room_night_wire")],
          },
          200,
        );
      }
      if (url.includes("/me/services") || url.includes("/me/disclosures") || url.includes("/memories")) {
        return jsonResponse({ detail: "Session expired" }, 401);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" onAuthorizationLost={onAuthLost} />);

    // Initially loaded with live room and pending count 1
    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
      expect(screen.getByTestId("masthead-privacy-count").textContent).toBe("1");
    });

    // Opening Privacy hits 401 -> propagates auth loss, closes drawer, zeroes badge, clears snapshot via useLastRoom(principalId: null)
    fireEvent.click(screen.getByTestId("masthead-privacy-button"));

    await waitFor(() => {
      expect(onAuthLost).toHaveBeenCalledWith("unauthorized");
      expect(screen.queryByTestId("privacy-drawer")).toBeNull();
      expect(screen.queryByText("HOLD & TRIM")).toBeNull();
      expect(screen.getByText("Sign in to reopen your saved room.")).toBeTruthy();
      expect(screen.getByTestId("masthead-privacy-count").textContent).toBe("0");
    });

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("propagates 403 authorization loss from useRoomsWorkspace and clears cached room state", async () => {
    const onAuthLost = vi.fn();
    const sseStreams: Array<{ readonly close: () => void }> = [];

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse({ detail: "Forbidden" }, 403);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" onAuthorizationLost={onAuthLost} />);

    await waitFor(() => {
      expect(onAuthLost).toHaveBeenCalledWith("forbidden");
      expect(screen.queryByText("HOLD & TRIM")).toBeNull();
      expect(screen.getByText("Sign in to reopen your saved room.")).toBeTruthy();
    });

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("keeps the session active on room-level 404 (not_found) so the user can switch rooms without full-session lockout (F1)", async () => {
    const onAuthLost = vi.fn();
    const sseStreams: Array<{ readonly close: () => void }> = [];

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 8,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 6,
                contribution_count: 6,
                last_selected: true,
                updated_at: "2026-12-22T22:42:11Z",
              },
              {
                room_id: "room_missing_nw",
                title: "Archived Desk",
                profile: "night_wire",
                revision: 3,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 2,
                contribution_count: 0,
                last_selected: false,
                updated_at: "2026-12-22T22:42:11Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.endsWith("/rooms/room_night_wire")) {
        return jsonResponse(makeRoomDetail("room_night_wire", "Night Wire", "night_wire", 8), 200);
      }
      if (url.endsWith("/rooms/room_missing_nw/snapshot")) {
        return jsonResponse({ detail: "Room not found" }, 404);
      }
      if (url.endsWith("/rooms/room_missing_nw")) {
        return jsonResponse(
          makeRoomDetail("room_missing_nw", "Archived Desk", "night_wire", 3),
          200,
        );
      }
      if (url.includes("/draft")) {
        return jsonResponse({ draft: null }, 200);
      }
      if (url.includes("/presence")) {
        return jsonResponse(
          {
            room_id: "room_night_wire",
            durable: false,
            human_presence: [],
            bot_availability: [],
            captured_at: "2026-12-22T22:42:11Z",
          },
          200,
        );
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.includes("/bots")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/runs")) {
        return jsonResponse({ room_id: "room_night_wire", items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        return jsonResponse({ principal_id: "prn_owner_human", items: [] }, 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" onAuthorizationLost={onAuthLost} />);

    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    });

    // Switch to the 404 room via the ROOMS tab
    fireEvent.click(await screen.findByRole("tab", { name: /ROOMS · 2/i }));
    fireEvent.click(await screen.findByRole("button", { name: /Archived Desk/i }));

    // 404 notifies onAuthorizationLost("not_found") WITHOUT triggering unauthorized sign-in lockout
    await waitFor(() => {
      expect(onAuthLost).toHaveBeenCalledWith("not_found");
    });
    expect(screen.queryByText("Sign in to reopen your saved room.")).toBeNull();

    // User can immediately switch back to the healthy Night Wire room from the left rail
    fireEvent.click(screen.getByRole("tab", { name: /ROOMS · 2/i }));
    fireEvent.click(await screen.findByRole("button", { name: /Night Wire/i }));
    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    });

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("scopes multi-room state to the authenticated non-owner member principal (never owner_principal_id) and forwards nightWireOptions.baseUrl to /rooms (F2, F3)", async () => {
    const sseStreams: Array<{ readonly close: () => void }> = [];
    const requestedUrls: string[] = [];
    const customBaseUrl = "http://127.0.0.1:8787/api/v1";
    const memberPrincipalId = "prn_member_analyst";
    const generalSnapshotBase = makeGeneralRoomSnapshot();
    const generalSnapshot = {
      ...generalSnapshotBase,
      participants: [
        ...generalSnapshotBase.participants,
        {
          principal_id: "prn_atlas_bot",
          kind: "bot" as const,
          display_name: "Atlas",
          handle: "@atlas",
          role: "bot" as const,
          specialty: "desk chief",
          status: "active" as const,
          joined_at: "2026-12-22T20:01:30Z",
        },
      ],
    };

    const memberPreferences = {
      ...goldenPreferences,
      principal_id: memberPrincipalId,
    };
    const memberSession = {
      ...goldenSession,
      principal: {
        ...goldenSession.principal,
        principal_id: memberPrincipalId,
        display_name: "Analyst Member",
      },
    };

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      requestedUrls.push(url);

      if (url.endsWith("/preferences")) {
        return jsonResponse(memberPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(memberSession, 200);
      }
      if (url === `${customBaseUrl}/rooms`) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 8,
                role: "member",
                room_role: "member",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 6,
                contribution_count: 6,
                last_selected: true,
                updated_at: "2026-12-22T22:42:11Z",
              },
              {
                room_id: "room_war_room",
                title: "NVDA Print War-Room",
                profile: "general",
                revision: 12,
                role: "member",
                room_role: "member",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 2,
                contribution_count: 1,
                last_selected: false,
                updated_at: "2026-12-22T22:43:00Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.endsWith("/rooms/room_war_room/snapshot")) {
        return jsonResponse(generalSnapshot, 200);
      }
      if (url.endsWith("/rooms/room_night_wire")) {
        return jsonResponse(makeRoomDetail("room_night_wire", "Night Wire", "night_wire", 8), 200);
      }
      if (url.endsWith("/rooms/room_war_room")) {
        return jsonResponse(
          makeRoomDetail("room_war_room", "NVDA Print War-Room", "general", 12),
          200,
        );
      }
      if (url.includes("/draft")) {
        return jsonResponse({ draft: null }, 200);
      }
      if (url.includes("/presence")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse(
          {
            room_id: roomId,
            durable: false,
            human_presence: [],
            bot_availability: [],
            captured_at: "2026-12-22T22:42:11Z",
          },
          200,
        );
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.includes("/bots")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/runs")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse({ room_id: roomId, items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        return jsonResponse({ principal_id: memberPrincipalId, items: [] }, 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    const activeContexts: Array<{
      readonly roomId: string | null;
      readonly principalId: string | null;
    }> = [];

    // Render TerminalQApp directly with enableMultiRoom to verify onActiveRoomChange principalId + baseUrl forwarding
    render(
      <TerminalQApp
        productName="TerminalQ"
        enableMultiRoom={true}
        nightWireOptions={{ baseUrl: customBaseUrl }}
        onActiveRoomChange={(ctx) => {
          activeContexts.push({ roomId: ctx.roomId, principalId: ctx.principalId });
        }}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
      expect(requestedUrls).toContain(`${customBaseUrl}/rooms`);
    });

    // Never falls back to owner_principal_id ("prn_owner_human") for a non-owner member!
    await waitFor(() => {
      expect(activeContexts.some((ctx) => ctx.principalId === memberPrincipalId)).toBe(true);
    });
    expect(activeContexts.some((ctx) => ctx.principalId === "prn_owner_human")).toBe(false);

    // Switch into general room and verify RoomsWorkspaceRoomView also reports memberPrincipalId, never owner_principal_id
    fireEvent.click(screen.getByRole("tab", { name: /ROOMS · 2/i }));
    fireEvent.click(await screen.findByRole("button", { name: /NVDA Print War-Room/i }));
    await screen.findByTestId("rooms-workspace-layout");

    await waitFor(() => {
      expect(
        activeContexts.some(
          (ctx) => ctx.roomId === "room_war_room" && ctx.principalId === memberPrincipalId,
        ),
      ).toBe(true);
    });
    expect(activeContexts.some((ctx) => ctx.principalId === "prn_owner_human")).toBe(false);

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("traps Tab/Shift+Tab focus inside modal Privacy Drawer, moves DOM focus on arrow/Home/End in rail & inspector tablists, and avoids unrelated bot fallback on missing SPEC (F4, F5, F7)", async () => {
    const sseStreams: Array<{ readonly close: () => void }> = [];
    const generalSnapshotBase = makeGeneralRoomSnapshot();
    const generalSnapshot = {
      ...generalSnapshotBase,
      participants: [
        ...generalSnapshotBase.participants,
        {
          principal_id: "prn_atlas_bot",
          kind: "bot" as const,
          display_name: "Atlas",
          handle: "@atlas",
          role: "bot" as const,
          specialty: "desk chief",
          status: "active" as const,
          joined_at: "2026-12-22T20:01:30Z",
        },
      ],
    };

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;

      if (url.endsWith("/preferences")) {
        return jsonResponse(goldenPreferences, 200);
      }
      if (url.endsWith("/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/rooms")) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 8,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 6,
                contribution_count: 6,
                last_selected: true,
                updated_at: "2026-12-22T22:42:11Z",
              },
              {
                room_id: "room_war_room",
                title: "NVDA Print War-Room",
                profile: "general",
                revision: 12,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 2,
                contribution_count: 1,
                last_selected: false,
                updated_at: "2026-12-22T22:43:00Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/rooms/room_night_wire/snapshot")) {
        return jsonResponse(nightWireSnapshotRaw, 200);
      }
      if (url.endsWith("/rooms/room_war_room/snapshot")) {
        return jsonResponse(generalSnapshot, 200);
      }
      if (url.endsWith("/rooms/room_night_wire")) {
        return jsonResponse(makeRoomDetail("room_night_wire", "Night Wire", "night_wire", 8), 200);
      }
      if (url.endsWith("/rooms/room_war_room")) {
        return jsonResponse(
          makeRoomDetail("room_war_room", "NVDA Print War-Room", "general", 12),
          200,
        );
      }
      if (url.includes("/draft")) {
        return jsonResponse({ draft: null }, 200);
      }
      if (url.includes("/presence")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse(
          {
            room_id: roomId,
            durable: false,
            human_presence: [],
            bot_availability: [],
            captured_at: "2026-12-22T22:42:11Z",
          },
          200,
        );
      }
      if (url.includes("/events")) {
        const stream = createControlledSseResponse();
        sseStreams.push(stream);
        return stream.response;
      }
      if (url.includes("/bots")) {
        // Only VIGIL has a runtime capability spec; ATLAS is intentionally absent to verify F7.
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse({ items: [makeBotSummary(roomId)] }, 200);
      }
      if (url.includes("/runs")) {
        const roomId = url.includes("room_war_room") ? "room_war_room" : "room_night_wire";
        return jsonResponse({ room_id: roomId, items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        return jsonResponse({ principal_id: "prn_owner_human", items: [] }, 200);
      }
      if (url.includes("/me/services")) {
        return jsonResponse(
          { principal_id: "prn_owner_human", items: [], next_cursor: null, total: 0 },
          200,
        );
      }
      if (url.includes("/me/disclosures")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            pending_count: 0,
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/memories/suggestions")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            pending_count: 0,
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/memories")) {
        return jsonResponse(goldenMemories, 200);
      }
      if (url.includes("/me/deletions")) {
        return jsonResponse(
          {
            principal_id: "prn_owner_human",
            items: [],
            outstanding_count: 0,
            completed_count: 0,
            backup_retention_days: 14,
            backup_retention_notice: "Encrypted local backups follow a 14-day rolling window.",
            next_cursor: null,
            total: 0,
          },
          200,
        );
      }
      if (url.includes("/privacy-policy")) {
        return jsonResponse(makeRoomPrivacyPolicy("room_night_wire", 2), 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" />);

    await waitFor(() => {
      expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
    });

    // F5 (DeskRail): ArrowRight/Home/End move both selection and DOM focus between DESK and ROOMS tabs
    const deskTab = await screen.findByRole("tab", { name: /DESK · 5/i });
    const roomsTab = await screen.findByRole("tab", { name: /ROOMS · 2/i });
    deskTab.focus();
    fireEvent.keyDown(deskTab, { key: "ArrowRight" });
    expect(roomsTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(roomsTab);

    fireEvent.keyDown(roomsTab, { key: "Home" });
    expect(deskTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(deskTab);

    fireEvent.keyDown(deskTab, { key: "End" });
    expect(roomsTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(roomsTab);

    fireEvent.keyDown(roomsTab, { key: "ArrowLeft" });
    expect(deskTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(deskTab);

    // F5 (NightWireWorkspace right inspector): ArrowRight/Home/End move both selection and DOM focus
    const briefTab = screen.getByRole("tab", { name: /^BRIEF$/i });
    const botSpecTab = screen.getByRole("tab", { name: /^BOT SPEC$/i });
    briefTab.focus();
    fireEvent.keyDown(briefTab, { key: "ArrowRight" });
    expect(botSpecTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(botSpecTab);

    fireEvent.keyDown(botSpecTab, { key: "Home" });
    expect(briefTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(briefTab);

    // F7 (NightWireWorkspace): clicking SPEC for ATLAS (no runtime spec loaded) must NOT fall back to VIGIL's spec
    const atlasSpecBtn = screen.getByRole("button", { name: "Inspect ATLAS bot spec" });
    fireEvent.click(atlasSpecBtn);
    const nightwireSpecPanel = await screen.findByTestId("nightwire-bot-spec-panel");
    expect(within(nightwireSpecPanel).getByText("ATLAS")).toBeTruthy();
    expect(
      within(nightwireSpecPanel).queryByText("connector.brokerage_lots.read_tax_basis"),
    ).toBeNull();

    // F4 (Privacy Drawer): Tab on last focusable wraps to first, Shift+Tab on first wraps to last
    const mastheadPrivacyBtn = screen.getByTestId("masthead-privacy-button");
    fireEvent.click(mastheadPrivacyBtn);
    const drawer = await screen.findByTestId("privacy-drawer");
    await waitFor(() => expect(screen.getByTestId("services-panel")).toBeTruthy());

    const focusableSelector =
      'a[href], button:not([disabled]):not([tabindex="-1"]), input:not([disabled]):not([tabindex="-1"]), select:not([disabled]):not([tabindex="-1"]), textarea:not([disabled]):not([tabindex="-1"]), [tabindex]:not([tabindex="-1"])';
    const focusables = Array.from(drawer.querySelectorAll<HTMLElement>(focusableSelector)).filter(
      (el) => !el.hasAttribute("disabled") && el.getAttribute("aria-hidden") !== "true" && !el.closest("[hidden]"),
    );
    expect(focusables.length).toBeGreaterThanOrEqual(2);
    const firstFocusable = focusables[0]!;
    const lastFocusable = focusables[focusables.length - 1]!;

    firstFocusable.focus();
    fireEvent.keyDown(drawer, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(lastFocusable);

    fireEvent.keyDown(drawer, { key: "Tab" });
    expect(document.activeElement).toBe(firstFocusable);

    // Close via toggle button click (F6 pure updater -> focus restores cleanly via effect)
    fireEvent.click(screen.getByTestId("privacy-drawer-close"));
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    expect(document.activeElement).toBe(mastheadPrivacyBtn);

    // F5 (RoomsRail inside RoomsWorkspaceLayout): ArrowRight/Home/End move selection + DOM focus
    fireEvent.click(roomsTab);
    fireEvent.click(await screen.findByRole("button", { name: /NVDA Print War-Room/i }));
    await screen.findByTestId("rooms-workspace-layout");

    const roomsRailDeskTab = screen.getByRole("tab", { name: /DESK · 2/i });
    const roomsRailRoomsTab = screen.getByRole("tab", { name: /ROOMS · 2/i });
    roomsRailDeskTab.focus();
    fireEvent.keyDown(roomsRailDeskTab, { key: "ArrowRight" });
    expect(roomsRailRoomsTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(roomsRailRoomsTab);

    fireEvent.keyDown(roomsRailRoomsTab, { key: "Home" });
    expect(roomsRailDeskTab.getAttribute("aria-selected")).toBe("true");
    expect(document.activeElement).toBe(roomsRailDeskTab);

    // F7 (RoomInspector): clicking SPEC for Atlas (missing runtime spec) shows targeted empty notice without falling back to Vigil
    fireEvent.click(screen.getByRole("button", { name: "Inspect Atlas bot spec" }));
    const roomsSpecPanel = await screen.findByTestId("inspector-bot-spec-panel");
    expect(
      within(roomsSpecPanel).getByText("No runtime capability spec loaded for prn_atlas_bot."),
    ).toBeTruthy();
    expect(
      within(roomsSpecPanel).queryByText("connector.brokerage_lots.read_tax_basis"),
    ).toBeNull();

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("never falls back to owner_principal_id in the baseline fallback shell when principalId is omitted or belongs to a non-owner member", async () => {
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/rooms")) {
        return jsonResponse({ rooms: [] }, 200);
      }
      if (url.includes("/bots")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/runs")) {
        return jsonResponse({ room_id: "room_night_wire", items: [] }, 200);
      }
      if (url.includes("/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.includes("/me/approvals")) {
        return jsonResponse({ principal_id: "prn_member_analyst", items: [] }, 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    const emittedWhenOmitted: Array<string | null> = [];
    const { rerender } = render(
      <TerminalQAppView
        productName="TerminalQ"
        enableMultiRoom={true}
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: baselineRoomSnapshotRaw as unknown as RoomSnapshot,
          notice: null,
        }}
        onActiveRoomChange={(ctx) => {
          emittedWhenOmitted.push(ctx.principalId);
        }}
      />,
    );

    await waitFor(() => {
      expect(emittedWhenOmitted.length).toBeGreaterThan(0);
    });
    expect(emittedWhenOmitted.every((id) => id === null)).toBe(true);
    expect(emittedWhenOmitted).not.toContain("prn_owner_human");

    const emittedForMember: Array<string | null> = [];
    rerender(
      <TerminalQAppView
        productName="TerminalQ"
        enableMultiRoom={true}
        principalId="prn_member_analyst"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: baselineRoomSnapshotRaw as unknown as RoomSnapshot,
          notice: null,
        }}
        onActiveRoomChange={(ctx) => {
          emittedForMember.push(ctx.principalId);
        }}
      />,
    );

    await waitFor(() => {
      expect(emittedForMember).toContain("prn_member_analyst");
    });
    expect(emittedForMember).not.toContain("prn_owner_human");
  });

  it("auto-enters the user's private default room with a visible left rooms list when no last room is saved", async () => {
    const sseStreams: Array<{ readonly close: () => void }> = [];
    const emptyNightWireSnapshot = {
      room: {
        room_id: "room_night_wire",
        title: "Night Wire",
        profile: "night_wire",
        owner_principal_id: "prn_owner_human",
        revision: 1,
        created_at: "2026-01-10T09:00:00Z",
      },
      mode: "synthetic",
      synthetic: true,
      revision: 1,
      watermark: {
        event_seq: 1,
        captured_at: "2026-01-10T09:00:00Z",
      },
      participants: [
        {
          principal_id: "prn_owner_human",
          kind: "human",
          display_name: "Demo Owner",
          handle: "@owner",
          role: "owner",
          specialty: null,
          status: "active",
          joined_at: "2026-01-10T09:00:00Z",
        },
      ],
      contributions: [],
      artifacts: [],
      evidence: [],
      counts: {
        participants: 1,
        human_participants: 1,
        bot_participants: 0,
        contributions: 0,
        messages: 0,
        dispatches: 0,
        syntheses: 0,
        evidence_items: 0,
        dissent_items: 0,
      },
      generated_at: "2026-01-10T09:00:00Z",
    };

    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/api/v1/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/api/v1/preferences")) {
        return jsonResponse(
          {
            ...goldenPreferences,
            last_selected_room_id: null,
            last_selected_status: "none",
          },
          200,
        );
      }
      if (url.endsWith("/api/v1/rooms")) {
        return jsonResponse(
          {
            rooms: [
              {
                room_id: "room_night_wire",
                title: "Night Wire",
                profile: "night_wire",
                revision: 1,
                role: "owner",
                room_role: "owner",
                room_kind: "persistent",
                room_status: "active",
                participant_count: 1,
                contribution_count: 0,
                last_selected: false,
                updated_at: "2026-01-10T09:00:00Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire")) {
        return jsonResponse(
          {
            room: {
              room_id: "room_night_wire",
              title: "Night Wire",
              profile: "night_wire",
              owner_principal_id: "prn_owner_human",
              revision: 1,
              created_at: "2026-01-10T09:00:00Z",
              room_kind: "persistent",
              room_status: "active",
            },
            policy: {
              room_id: "room_night_wire",
              roster_revision: 1,
              visibility: "private",
              allow_member_invites: false,
            },
            members: [
              {
                principal_id: "prn_owner_human",
                kind: "human",
                display_name: "Demo Owner",
                handle: "@owner",
                role: "owner",
                status: "active",
                joined_at: "2026-01-10T09:00:00Z",
              },
            ],
          },
          200,
        );
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/snapshot")) {
        return jsonResponse(emptyNightWireSnapshot, 200);
      }
      if (url.includes("/api/v1/rooms/room_night_wire/events")) {
        const controlled = createControlledSseResponse();
        sseStreams.push(controlled);
        return controlled.response;
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/draft")) {
        return jsonResponse({ room_id: "room_night_wire", body: "", updated_at: null }, 200);
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/reading-position")) {
        return jsonResponse(
          { room_id: "room_night_wire", last_read_event_seq: 0, updated_at: null },
          200,
        );
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/presence")) {
        return jsonResponse({ room_id: "room_night_wire", items: [] }, 200);
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/bots")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/runs")) {
        return jsonResponse({ room_id: "room_night_wire", items: [] }, 200);
      }
      if (url.endsWith("/api/v1/rooms/room_night_wire/tool-calls")) {
        return jsonResponse({ items: [] }, 200);
      }
      if (url.endsWith("/api/v1/me/approvals")) {
        return jsonResponse({ principal_id: "prn_owner_human", items: [] }, 200);
      }
      if (url.includes("/api/v1/memories")) {
        return jsonResponse(goldenMemories, 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" />);

    const roomsTab = await screen.findByRole("tab", { name: /^ROOMS · 1$/ });
    await waitFor(() => {
      expect(roomsTab.getAttribute("aria-selected")).toBe("true");
    });
    const activeRoomButton = await screen.findByRole("button", { name: /Night Wire/i });
    expect(activeRoomButton.getAttribute("data-room-id")).toBe("room_night_wire");
    expect(activeRoomButton.getAttribute("aria-current")).toBe("page");
    expect(screen.queryByText("No saved room is selected.")).toBeNull();
    expect(screen.getByTestId("rail-new-room-button")).toBeTruthy();
    expect(screen.getByTestId("masthead-privacy-button")).toBeTruthy();

    for (const stream of sseStreams) {
      stream.close();
    }
  });

  it("renders the rooms workspace with a + NEW trigger instead of a dead-end empty shell when zero rooms exist", async () => {
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/api/v1/session")) {
        return jsonResponse(goldenSession, 200);
      }
      if (url.endsWith("/api/v1/preferences")) {
        return jsonResponse(
          {
            ...goldenPreferences,
            last_selected_room_id: null,
            last_selected_status: "none",
          },
          200,
        );
      }
      if (url.endsWith("/api/v1/rooms")) {
        return jsonResponse({ rooms: [] }, 200);
      }
      if (url.endsWith("/api/v1/me/approvals")) {
        return jsonResponse({ principal_id: "prn_owner_human", items: [] }, 200);
      }
      if (url.includes("/api/v1/memories")) {
        return jsonResponse(goldenMemories, 200);
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<App productName="TerminalQ" />);

    await screen.findByTestId("rooms-workspace-layout");
    expect(screen.queryByText("No saved room is selected.")).toBeNull();
    expect(screen.getByTestId("open-create-room-button")).toBeTruthy();
    expect(screen.getByTestId("rooms-count").textContent).toBe("0 rooms");
  });
});
