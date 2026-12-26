import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiPayloadError } from "../src/api/client";
import {
  PrivacyConflictProblemError,
  createServicesPrivacyClient,
  type DisclosureDecisionResult,
  type DisclosureList,
  type DisclosureProposal,
  type ServiceBinding,
  type ServiceBindingList,
  type ServiceRevokeResult,
} from "../src/api/servicesPrivacy";
import {
  DisclosureApprovalCard,
  type CardDisclosureProposal,
} from "../src/components/DisclosureApprovalCard";
import {
  ServicesPanel,
  type PanelServiceBinding,
} from "../src/components/ServicesPanel";
import { usePrivacyServices } from "../src/hooks/usePrivacyServices";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const TOKENS_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/tokens.css");

// Compile-time parity check: generated /api/v1 types remain directly assignable to component props.
type AssertAssignable<To, From extends To> = [To, From];
type ContractComponentParity = readonly [
  AssertAssignable<PanelServiceBinding, ServiceBinding>,
  AssertAssignable<CardDisclosureProposal, DisclosureProposal>,
];
const CONTRACT_COMPONENT_PARITY: ContractComponentParity | null = null;
void CONTRACT_COMPONENT_PARITY;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const DIGEST_V1 = "a".repeat(64);
const DIGEST_V2 = "b".repeat(64);

function makeServiceBinding(overrides: Partial<ServiceBinding> = {}): ServiceBinding {
  return {
    binding_id: "srv_demo_portfolio_01",
    owner_principal_id: "prn_owner_demo",
    provider: "portfolio",
    account_ref: "acct_demo_core_01",
    account_label: "Synthetic Retirement Portfolio",
    granted_scopes: ["portfolio:read", "portfolio:positions:read"],
    read_only: true,
    status: "connected",
    vault_ref: "vlt_demo_portfolio_001",
    vault_status: "available",
    permitted_bot_ids: ["prn_bot_analyst"],
    permitted_room_ids: ["room_night_wire"],
    processing_policy: {
      default_destination: {
        kind: "local",
        endpoint_id: "anvil-local-router",
      },
      allowed_local_endpoints: ["anvil-local-router"],
      selected_external_destinations: [],
      paid_api_opt_in: false,
      paid_api_disabled_in_v1: true,
    },
    expires_at: "2027-01-15T00:00:00Z",
    revoked_at: null,
    policy_version: 3,
    revision: 2,
    recent_activity: [
      {
        activity_id: "act_demo_01",
        binding_id: "srv_demo_portfolio_01",
        actor_principal_id: "prn_owner_demo",
        bot_id: "prn_bot_analyst",
        room_id: "room_night_wire",
        run_id: "run_demo_01",
        outcome: "allowed",
        summary: "Read-only portfolio snapshot inspected for private concentration check.",
        policy_version: 3,
        occurred_at: "2026-12-20T18:10:00Z",
      },
    ],
    created_at: "2026-12-01T10:00:00Z",
    updated_at: "2026-12-20T18:10:00Z",
    ...overrides,
  };
}

function makeDisclosureProposal(
  overrides: Partial<DisclosureProposal> = {},
): DisclosureProposal {
  return {
    disclosure_id: "dsc_demo_01",
    owner_principal_id: "prn_owner_demo",
    requester_bot_id: "prn_bot_analyst",
    requester_display_name: "Risk Desk Bot",
    initiating_principal_id: "prn_owner_demo",
    source_binding_id: "srv_demo_portfolio_01",
    source_run_id: "run_demo_01",
    destination_room_id: "room_night_wire",
    audience_scope: "room_members",
    proposed_summary:
      "Single-name equity weight is 22.1% vs 15.0% target cap; consider staging a 7.1 pt trim.",
    content_sha256: DIGEST_V1,
    non_recallable_notice:
      "Once approved and published into this room, other participants can read or copy this summary and it cannot be recalled.",
    processing_destination: {
      kind: "local",
      endpoint_id: "anvil-local-router",
    },
    policy_version: 3,
    status: "pending",
    revision: 1,
    expires_at: "2026-12-27T12:00:00Z",
    published_contribution_id: null,
    invalidation_reason: null,
    created_at: "2026-12-26T06:00:00Z",
    updated_at: "2026-12-26T06:00:00Z",
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": contentType,
      "Cache-Control": "no-store",
    },
  });
}

function makePrivacyConflictResponse(
  code: "stale_revision" | "approval_invalidated" | "conflicting_idempotency_key" | "policy_changed",
  instance = "/api/v1/me/disclosures/dsc_demo_01/decide",
): Response {
  return jsonResponse(
    {
      type: "https://terminalq.local/problems/privacy-conflict",
      title: "Conflict",
      status: 409,
      detail: "The privacy operation could not be completed because of a conflict.",
      code,
      instance,
    },
    409,
    "application/problem+json",
  );
}

describe("servicesPrivacy API client", () => {
  it("sends credentials same-origin and cache no-store, and validates responses", async () => {
    const binding = makeServiceBinding();
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      expect(init?.credentials).toBe("same-origin");
      expect(init?.cache).toBe("no-store");
      if (url.endsWith("/me/services") && init?.method === "GET") {
        const list: ServiceBindingList = {
          principal_id: "prn_owner_demo",
          items: [binding],
          next_cursor: null,
          total: 1,
        };
        return jsonResponse(list, 200);
      }
      if (url.endsWith("/me/services") && init?.method === "POST") {
        return jsonResponse(binding, 201);
      }
      return new Response("Not Found", { status: 404 });
    });

    const client = createServicesPrivacyClient({ fetchImplementation: fetchMock });
    const list = await client.listServices();
    expect(list.items).toHaveLength(1);
    expect(list.items[0]?.binding_id).toBe("srv_demo_portfolio_01");

    const created = await client.connectService({
      provider: "portfolio",
      account_ref: "acct_demo_core_01",
      account_label: "Synthetic Retirement Portfolio",
      granted_scopes: ["portfolio:read"],
      vault_ref: "vlt_demo_portfolio_001",
    });
    expect(created.read_only).toBe(true);
  });

  it("fails closed with ApiPayloadError if a response leaks credential-shaped fields", async () => {
    const leakingPayload = {
      ...makeServiceBinding(),
      api_key: "should-never-appear",
    };
    const fetchMock = vi.fn(async () => jsonResponse(leakingPayload, 200));
    const client = createServicesPrivacyClient({ fetchImplementation: fetchMock });

    await expect(client.getService("srv_demo_portfolio_01")).rejects.toBeInstanceOf(
      ApiPayloadError,
    );
  });

  it("parses HTTP 409 PrivacyConflictProblem into PrivacyConflictProblemError", async () => {
    const fetchMock = vi.fn(async () => makePrivacyConflictResponse("approval_invalidated"));
    const client = createServicesPrivacyClient({ fetchImplementation: fetchMock });

    try {
      await client.decideDisclosure("dsc_demo_01", {
        decision: "approve_once",
        expected_revision: 1,
        expected_content_sha256: DIGEST_V1,
        expected_destination_room_id: "room_night_wire",
        expected_audience_scope: "room_members",
        expected_policy_version: 3,
        acknowledge_non_recallable: true,
      });
      expect.unreachable("Expected PrivacyConflictProblemError");
    } catch (error) {
      expect(error).toBeInstanceOf(PrivacyConflictProblemError);
      const conflict = error as PrivacyConflictProblemError;
      expect(conflict.status).toBe(409);
      expect(conflict.code).toBe("approval_invalidated");
      expect(conflict.isConflict).toBe(true);
    }
  });
});

describe("usePrivacyServices hook + panel integration", () => {
  it("loads services/disclosures, supports full lifecycle, and prompts refresh on HTTP 409 without overwriting newer decisions", async () => {
    let currentBinding = makeServiceBinding();
    let currentDisclosure = makeDisclosureProposal();
    let decideReturnsConflict = true;

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";

      if (url.endsWith("/me/services") && method === "GET") {
        const list: ServiceBindingList = {
          principal_id: "prn_owner_demo",
          items: [currentBinding],
          next_cursor: null,
          total: 1,
        };
        return jsonResponse(list, 200);
      }

      if (url.endsWith("/me/disclosures") && method === "GET") {
        const list: DisclosureList = {
          principal_id: "prn_owner_demo",
          items: [currentDisclosure],
          pending_count: currentDisclosure.status === "pending" ? 1 : 0,
          next_cursor: null,
          total: 1,
        };
        return jsonResponse(list, 200);
      }

      if (url.endsWith(`/me/services/${currentBinding.binding_id}`) && method === "PATCH") {
        const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
        currentBinding = makeServiceBinding({
          ...currentBinding,
          revision: currentBinding.revision + 1,
          granted_scopes: (body.granted_scopes as ServiceBinding["granted_scopes"]) ?? currentBinding.granted_scopes,
          permitted_bot_ids: (body.permitted_bot_ids as string[]) ?? currentBinding.permitted_bot_ids,
          permitted_room_ids: (body.permitted_room_ids as string[]) ?? currentBinding.permitted_room_ids,
          status: body.renew_binding ? "connected" : currentBinding.status,
        });
        return jsonResponse(currentBinding, 200);
      }

      if (url.endsWith(`/me/services/${currentBinding.binding_id}/revoke`) && method === "POST") {
        currentBinding = makeServiceBinding({
          ...currentBinding,
          revision: currentBinding.revision + 1,
          status: "revoked",
          vault_status: "revoked",
          revoked_at: "2026-12-26T06:30:00Z",
          permitted_bot_ids: [],
          permitted_room_ids: [],
        });
        const revokeResult: ServiceRevokeResult = {
          binding: currentBinding,
          revocation_epoch: 7,
          policy_version: 4,
          invalidated_disclosure_count: 0,
          invalidated_cache_entries: 2,
          revoked_at: "2026-12-26T06:30:00Z",
        };
        return jsonResponse(revokeResult, 200);
      }

      if (url.endsWith(`/me/disclosures/${currentDisclosure.disclosure_id}/decide`) && method === "POST") {
        if (decideReturnsConflict) {
          // Simulate another session having already decided with a newer revision
          currentDisclosure = makeDisclosureProposal({
            revision: 2,
            status: "denied",
            content_sha256: DIGEST_V2,
            decision: {
              decider_principal_id: "prn_owner_demo",
              decision: "deny",
              policy_version: 3,
              non_recallable_acknowledged: false,
              note: "Denied from another window",
              decided_at: "2026-12-26T06:25:00Z",
            },
          });
          return makePrivacyConflictResponse("stale_revision");
        }
        const result: DisclosureDecisionResult = {
          disclosure: currentDisclosure,
          published_contribution_id: null,
          decided_at: "2026-12-26T06:25:00Z",
        };
        return jsonResponse(result, 200);
      }

      return new Response("Not Found", { status: 404 });
    });

    interface HarnessViewProps {
      readonly state: ReturnType<typeof usePrivacyServices>;
    }

    function HarnessView({ state }: HarnessViewProps) {
      const activeDisclosure = state.disclosures[0];
      return (
        <div>
          <ServicesPanel
            services={state.services}
            selectedBindingId={state.selectedBindingId}
            availableBots={[
              { id: "prn_bot_analyst", label: "Risk Desk Bot" },
              { id: "prn_bot_macro", label: "Macro Desk Bot" },
            ]}
            availableRooms={[
              { id: "room_night_wire", label: "Night Wire Desk" },
              { id: "room_private_review", label: "Private Review" },
            ]}
            loading={state.loading}
            connecting={state.connecting}
            busyBindingIds={state.busyBindingIds}
            errorMessage={state.error?.detail ?? null}
            conflictByBindingId={state.conflictByBindingId}
            announcement={state.announcement}
            onSelectService={state.selectService}
            onInspectService={state.inspectService}
            onConnectService={state.connectService}
            onUpdateService={state.updateService}
            onRevokeService={state.revokeService}
            onRefreshService={state.refreshService}
            onRefreshAll={state.refresh}
          />
          {activeDisclosure ? (
            <DisclosureApprovalCard
              proposal={activeDisclosure}
              destinationRoomTitle="Night Wire Desk"
              busy={state.busyDisclosureIds.has(activeDisclosure.disclosure_id)}
              conflict={state.conflictByDisclosureId[activeDisclosure.disclosure_id] ?? null}
              onDecide={state.decideDisclosure}
              onRefreshState={state.refreshDisclosure}
            />
          ) : null}
        </div>
      );
    }

    function Harness() {
      const state = usePrivacyServices({ fetchImplementation: fetchMock });
      return <HarnessView state={state} />;
    }

    render(<Harness />);

    await waitFor(() => {
      expect(screen.getByTestId("service-detail-card")).toBeTruthy();
    });

    // Verify safe identity, vault_status in words, local Anvil router, and recent activity
    const detail = screen.getByTestId("service-detail-card");
    expect(within(detail).getAllByText(/Synthetic Retirement Portfolio/).length).toBeGreaterThan(0);
    expect(within(detail).getAllByText(/Vault available/i).length).toBeGreaterThan(0);
    expect(within(detail).getByText(/Local Anvil router/i)).toBeTruthy();
    expect(
      within(detail).getByText(/Read-only portfolio snapshot inspected for private concentration check/i),
    ).toBeTruthy();

    // Try approving disclosure -> hits HTTP 409 stale_revision
    const card = screen.getByTestId("disclosure-card-dsc_demo_01");
    const ackCheckbox = within(card).getByRole("checkbox");
    fireEvent.click(ackCheckbox);
    fireEvent.click(within(card).getByRole("button", { name: "Approve once" }));

    await waitFor(() => {
      expect(within(card).getByRole("alert").textContent).toMatch(/HTTP 409/i);
    });

    // Focus moved to Refresh proposal state button, and local status was NOT overwritten to approved
    const refreshBtn = within(card).getByRole("button", { name: "Refresh proposal state" });
    expect(document.activeElement).toBe(refreshBtn);
    expect(within(card).getByText("Pending approval")).toBeTruthy();

    // Click refresh -> loads newer "Denied" decision from server
    decideReturnsConflict = false;
    fireEvent.click(refreshBtn);
    await waitFor(() => {
      expect(within(card).getByText("Denied")).toBeTruthy();
      expect(within(card).getByText(/Denied from another window/)).toBeTruthy();
    });

    // Disconnect service via two-step confirmation
    fireEvent.click(within(detail).getByRole("button", { name: "Disconnect service" }));
    const confirmDisconnect = within(detail).getByRole("button", { name: "Confirm disconnect" });
    expect(document.activeElement).toBe(confirmDisconnect);
    fireEvent.click(confirmDisconnect);

    await waitFor(() => {
      expect(within(detail).getAllByText(/Status: Revoked/i).length).toBeGreaterThan(0);
      expect(within(detail).getAllByText(/Vault revoked/i).length).toBeGreaterThan(0);
    });
  });
});

describe("ServicesPanel workflows, zero-credential guarantee, and WCAG 2.2 AA", () => {
  it("supports connect, inspect, reauthorize, restrict (scopes/bots/rooms), and disconnect with zero credential values rendered", async () => {
    const onConnect = vi.fn();
    const onUpdate = vi.fn();
    const onRevoke = vi.fn();
    const onInspect = vi.fn();

    const portfolio = makeServiceBinding();
    const watchlist = makeServiceBinding({
      binding_id: "srv_demo_watchlist_02",
      provider: "watchlist",
      account_ref: "acct_demo_watch_02",
      account_label: "Synthetic Watchlist Feed",
      granted_scopes: ["watchlist:read"],
      status: "expired",
      vault_ref: "vlt_demo_watchlist_002",
      vault_status: "unavailable",
      permitted_bot_ids: [],
      permitted_room_ids: [],
      recent_activity: [],
    });

    const { container } = render(
      <ServicesPanel
        services={[portfolio, watchlist]}
        availableBots={[
          { id: "prn_bot_analyst", label: "Risk Desk Bot" },
          { id: "prn_bot_macro", label: "Macro Desk Bot" },
        ]}
        availableRooms={[
          { id: "room_night_wire", label: "Night Wire Desk" },
          { id: "room_temp_01", label: "Temporary Room" },
        ]}
        onConnectService={onConnect}
        onInspectService={onInspect}
        onUpdateService={onUpdate}
        onRevokeService={onRevoke}
      />,
    );

    // Zero credential values rendered (no raw token/secret/password or even vault_ref secret leak)
    expect(container.textContent).not.toMatch(/sk-|Bearer |password|secret_value/i);

    // Keyboard navigation between services (ArrowDown -> selects watchlist and moves focus)
    const firstItem = screen.getByRole("button", { name: /Synthetic Retirement Portfolio/i });
    const secondItem = screen.getByRole("button", { name: /Synthetic Watchlist Feed/i });
    firstItem.focus();
    fireEvent.keyDown(firstItem, { key: "ArrowDown" });
    expect(document.activeElement).toBe(secondItem);
    expect(onInspect).toHaveBeenCalledWith("srv_demo_watchlist_02");

    // Non-color status in words for expired + unavailable vault
    const detail = screen.getByTestId("service-detail-card");
    expect(within(detail).getByText("Status: Expired")).toBeTruthy();
    expect(within(detail).getAllByText(/Vault unavailable/i).length).toBeGreaterThan(0);

    // Reauthorize action
    fireEvent.click(within(detail).getByRole("button", { name: "Reauthorize" }));
    expect(onUpdate).toHaveBeenCalledWith("srv_demo_watchlist_02", {
      expected_revision: 2,
      renew_binding: true,
    });

    // Switch back to portfolio via ArrowUp and open Restrict editor
    fireEvent.keyDown(secondItem, { key: "ArrowUp" });
    expect(document.activeElement).toBe(firstItem);

    const restrictTrigger = within(detail).getByRole("button", { name: "Restrict access" });
    fireEvent.click(restrictTrigger);

    // Restrict scopes, bots, and rooms
    const restrictForm = screen.getByRole("form", {
      name: "Restrict service scopes, bots, and rooms",
    });
    const positionsCheckbox = within(restrictForm).getByLabelText(/Portfolio positions/i);
    fireEvent.click(positionsCheckbox); // uncheck positions
    const macroBotCheckbox = within(restrictForm).getByLabelText("Macro Desk Bot");
    fireEvent.click(macroBotCheckbox); // add Macro Desk Bot
    const nightWireRoomCheckbox = within(restrictForm).getByLabelText("Night Wire Desk");
    fireEvent.click(nightWireRoomCheckbox); // remove Night Wire Desk

    await act(async () => {
      fireEvent.submit(restrictForm);
    });

    expect(onUpdate).toHaveBeenCalledWith("srv_demo_portfolio_01", {
      expected_revision: 2,
      granted_scopes: ["portfolio:read"],
      permitted_bot_ids: ["prn_bot_analyst", "prn_bot_macro"],
      permitted_room_ids: [],
    });
    // Focus preserved back to Restrict trigger
    expect(document.activeElement).toBe(restrictTrigger);

    // Connect read-only service flow + Escape focus preservation
    const connectTrigger = screen.getByRole("button", { name: "Connect service" });
    fireEvent.click(connectTrigger);
    const connectForm = screen.getByRole("form", { name: "Connect read-only service" });
    const labelInput = within(connectForm).getByLabelText("Safe account label");
    expect(document.activeElement).toBe(labelInput);

    // Escape closes form and restores focus to connect trigger
    fireEvent.keyDown(connectForm, { key: "Escape" });
    expect(document.activeElement).toBe(connectTrigger);

    // Re-open and submit valid read-only connection
    fireEvent.click(connectTrigger);
    const reopenedForm = screen.getByRole("form", { name: "Connect read-only service" });
    fireEvent.change(within(reopenedForm).getByLabelText("Safe account label"), {
      target: { value: "Synthetic Market Feed" },
    });
    fireEvent.change(within(reopenedForm).getByLabelText("Safe account reference"), {
      target: { value: "acct_demo_mkt_03" },
    });
    fireEvent.change(within(reopenedForm).getByLabelText("Opaque vault handle (vlt_*)"), {
      target: { value: "vlt_demo_market_003" },
    });
    await act(async () => {
      fireEvent.submit(reopenedForm);
    });

    expect(onConnect).toHaveBeenCalledWith({
      provider: "portfolio",
      account_label: "Synthetic Market Feed",
      account_ref: "acct_demo_mkt_03",
      vault_ref: "vlt_demo_market_003",
      granted_scopes: ["portfolio:read", "portfolio:positions:read"],
    });
  });
});

describe("DisclosureApprovalCard workflows and WCAG 2.2 AA", () => {
  it("displays all required fields, enforces non-recallable acknowledgement for Approve once, and allows Deny directly", async () => {
    const onDecide = vi.fn();
    const proposal = makeDisclosureProposal();

    render(
      <DisclosureApprovalCard
        proposal={proposal}
        destinationRoomTitle="Night Wire Desk"
        onDecide={onDecide}
      />,
    );

    const card = screen.getByTestId("disclosure-card-dsc_demo_01");
    expect(within(card).getAllByText(/Risk Desk Bot/).length).toBeGreaterThan(0);
    expect(within(card).getByText(/Night Wire Desk \(room_night_wire\)/)).toBeTruthy();
    expect(within(card).getByText("Room members")).toBeTruthy();
    expect(within(card).getByText("2026-12-27T12:00:00Z")).toBeTruthy();
    expect(within(card).getByText(proposal.proposed_summary)).toBeTruthy();
    expect(within(card).getByText(proposal.non_recallable_notice)).toBeTruthy();

    // Clicking Approve once before checking acknowledgement shows alert and does NOT submit
    fireEvent.click(within(card).getByRole("button", { name: "Approve once" }));
    expect(within(card).getByRole("alert").textContent).toMatch(/cannot be recalled/i);
    expect(onDecide).not.toHaveBeenCalled();

    // Deny works directly without acknowledgement
    fireEvent.click(within(card).getByRole("button", { name: "Deny" }));
    expect(onDecide).toHaveBeenCalledWith("dsc_demo_01", {
      decision: "deny",
      expected_revision: 1,
      expected_content_sha256: DIGEST_V1,
      expected_destination_room_id: "room_night_wire",
      expected_audience_scope: "room_members",
      expected_policy_version: 3,
      acknowledge_non_recallable: undefined,
      note: null,
    });

    // Check acknowledgement and approve once
    onDecide.mockClear();
    fireEvent.click(within(card).getByRole("checkbox"));
    fireEvent.change(within(card).getByLabelText("Optional decision note"), {
      target: { value: "Approved for today's desk review" },
    });
    fireEvent.click(within(card).getByRole("button", { name: "Approve once" }));

    expect(onDecide).toHaveBeenCalledWith("dsc_demo_01", {
      decision: "approve_once",
      expected_revision: 1,
      expected_content_sha256: DIGEST_V1,
      expected_destination_room_id: "room_night_wire",
      expected_audience_scope: "room_members",
      expected_policy_version: 3,
      acknowledge_non_recallable: true,
      note: "Approved for today's desk review",
    });
  });

  it("verifies WCAG 2.2 AA contrast ratios, reduced-motion safety, and 320px narrow-viewport reflow", () => {
    // 1. Contrast ratio verification against Night Wire tokens.css (>= 4.5:1 AA)
    const tokensCss = readFileSync(TOKENS_CSS_PATH, "utf8");
    const tokenMap = new Map<string, string>();
    for (const match of tokensCss.matchAll(/(--nw-[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
      tokenMap.set(match[1]!, match[2]!.trim());
    }

    const parseHex = (hex: string) => {
      const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
      if (!m) {
        throw new Error(`Expected 6-digit hex color, got ${hex}`);
      }
      return {
        r: Number.parseInt(m[1]!.slice(0, 2), 16),
        g: Number.parseInt(m[1]!.slice(2, 4), 16),
        b: Number.parseInt(m[1]!.slice(4, 6), 16),
      };
    };

    const luminance = (c: { r: number; g: number; b: number }) => {
      const lin = (ch: number) => {
        const s = ch / 255;
        return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
    };

    const ratio = (fgToken: string, bgToken: string) => {
      const l1 = luminance(parseHex(tokenMap.get(fgToken)!));
      const l2 = luminance(parseHex(tokenMap.get(bgToken)!));
      return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    };

    const pairs: ReadonlyArray<readonly [string, string]> = [
      ["--nw-bone", "--nw-panel-bg"],
      ["--nw-bone", "--nw-card-bg"],
      ["--nw-bone", "--nw-rail-bg"],
      ["--nw-bone-2", "--nw-rail-bg"],
      ["--nw-dim", "--nw-panel-bg"],
      ["--nw-dim", "--nw-card-bg"],
      ["--nw-amber", "--nw-panel-bg"],
      ["--nw-amber", "--nw-card-bg"],
      ["--nw-masthead-ink", "--nw-amber"],
      ["--nw-positive-green", "--nw-rail-bg"],
      ["--nw-action-ink", "--nw-positive-green"],
      ["--nw-dissent-red", "--nw-rail-bg"],
      ["--nw-system-blue", "--nw-rail-bg"],
    ];

    for (const [fg, bg] of pairs) {
      expect(ratio(fg, bg), `${fg} on ${bg}`).toBeGreaterThanOrEqual(4.5);
    }

    // 2. Narrow 320px viewport reflow & reduced-motion safety (no animations/transitions, no fixed widths > 320px)
    const { container } = render(
      <div style={{ width: "320px", maxWidth: "320px" }}>
        <ServicesPanel services={[makeServiceBinding()]} />
        <DisclosureApprovalCard proposal={makeDisclosureProposal()} />
      </div>,
    );

    const servicesSection = screen.getByTestId("services-panel");
    const disclosureCard = screen.getByTestId("disclosure-card-dsc_demo_01");

    expect(servicesSection.style.maxWidth).toBe("100%");
    expect(servicesSection.style.minWidth).toBe("0px");
    expect(servicesSection.style.overflowWrap).toBe("anywhere");
    expect(disclosureCard.style.maxWidth).toBe("100%");
    expect(disclosureCard.style.minWidth).toBe("0px");
    expect(disclosureCard.style.overflowWrap).toBe("anywhere");

    // Zero inline animations or transitions (WCAG 2.3.3 reduced motion)
    for (const element of container.querySelectorAll<HTMLElement>("*")) {
      expect(element.style.animation).toBe("");
      expect(element.style.transition).toBe("");
    }
  });
});
