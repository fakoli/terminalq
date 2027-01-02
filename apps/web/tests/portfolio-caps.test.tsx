import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PortfolioCapsDialog } from "../src/components/PortfolioCapsDrawer";
import { RoomsWorkspaceLayout } from "../src/components/RoomsWorkspaceLayout";
import type { PortfolioPositionsResponse } from "../src/api/portfolioDesk";
import type { ServiceBinding } from "../src/api/servicesPrivacy";

const SAMPLE_POSITIONS: PortfolioPositionsResponse = {
  revision: 2,
  base_currency: "USD",
  positions: [
    {
      symbol: "NVDA",
      name: "NVIDIA Corp.",
      asset_class: "single_name_equity",
      shares: 140,
      market_value_cents: 1932000,
      last_price_cents: 13800,
      cost_basis_cents: 1540000,
      sector: "Semiconductors",
      weight_tenths_pct: 193,
      weight_display: "19.3%",
      cap_eligible: true,
      cap_status: "over_cap",
    },
  ],
  target_mix: {
    equity_pct: 80,
    fixed_income_pct: 18,
    cash_pct: 2,
  },
  single_name_cap_tenths_pct: 150,
  drift: {
    max_abs_drift_tenths_pct: 50,
    summary_display: "Max drift 5.0 pp (equity overweight)",
    rows: [
      {
        asset_class_group: "equity",
        actual_tenths_pct: 850,
        target_tenths_pct: 800,
        drift_tenths_pct: 50,
        display: "Equity 85.0% vs 80.0% (+5.0 pp)",
      },
    ],
  },
  breaches: [
    {
      symbol: "NVDA",
      weight_tenths_pct: 193,
      cap_tenths_pct: 150,
      over_tenths_pct: 43,
      display: "NVDA 19.3% (+4.3 pp over 15.0% cap)",
    },
  ],
  total_market_value_cents: 10000000,
  total_market_value_display: "$100,000.00",
  room_bot_read_grants: [
    {
      room_id: "room_night_wire",
      bot_read_allowed: false,
      disclosure_approval_required: true,
    },
  ],
  disclaimer:
    "Owner-private model portfolio view. Read-only analytics; not investment advice or trade execution.",
  updated_at: "2026-12-31T22:00:00Z",
};

const SAMPLE_BINDING: ServiceBinding = {
  binding_id: "svc_portfolio_01",
  owner_principal_id: "usr_owner_01",
  provider: "portfolio",
  account_ref: "acct_main",
  account_label: "Main brokerage",
  granted_scopes: ["portfolio:read", "portfolio:positions:read"],
  read_only: true,
  permitted_bot_ids: [],
  permitted_room_ids: [],
  status: "connected",
  vault_ref: "vlt_demo_portfolio_001",
  vault_status: "available",
  processing_policy: {
    default_destination: { kind: "local", endpoint_id: "local_anvil" },
    allowed_local_endpoints: ["local_anvil"],
    selected_external_destinations: [],
    paid_api_opt_in: false,
    paid_api_disabled_in_v1: true,
  },
  policy_version: 1,
  revision: 1,
  created_at: "2026-12-31T20:00:00Z",
  updated_at: "2026-12-31T20:00:00Z",
  recent_activity: [],
};

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": contentType, "Cache-Control": "no-store" },
  });
}

beforeEach(() => {
  if (!HTMLDialogElement.prototype.showModal) {
    HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
  }
  if (!HTMLDialogElement.prototype.close) {
    HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
      this.removeAttribute("open");
    };
  }
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Portfolio & Caps desk UI (T1306)", () => {
  it("hides Portfolio & Caps controls and fires zero portfolio requests for member/viewer accounts", () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockResolvedValue(jsonResponse({}));

    for (const sharedRole of ["member", "viewer"] as const) {
      render(
        <RoomsWorkspaceLayout
          rooms={[]}
          activeRoomId="room_night_wire"
          activeRoomTitle="Night Wire"
          activeRoomProfile="general"
          activeRoomMode="live"
          sharedRole={sharedRole}
          members={[]}
          evidence={[]}
          contributions={[]}
          viewportMode="desktop"
          onSelectRoom={vi.fn()}
        />,
      );
      expect(screen.queryByTestId("portfolio-caps-trigger")).toBeNull();
      cleanup();
    }

    const portfolioCalls = fetchSpy.mock.calls.filter(([url]) =>
      String(url).includes("/api/v1/portfolio"),
    );
    expect(portfolioCalls).toHaveLength(0);
  });

  it("renders server-computed values verbatim and defaults the per-room bot read toggle off", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions")) {
        return jsonResponse(SAMPLE_POSITIONS);
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [SAMPLE_BINDING], next_cursor: null, total: 1 });
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    expect(await screen.findByText("$100,000.00")).toBeTruthy();
    expect(screen.getByText("Max drift 5.0 pp (equity overweight)")).toBeTruthy();
    expect(screen.getByText("NVDA 19.3% (+4.3 pp over 15.0% cap)")).toBeTruthy();
    expect(screen.getByText("Equity 85.0% vs 80.0% (+5.0 pp)")).toBeTruthy();
    expect(screen.getByText("19.3%")).toBeTruthy();
    expect(screen.getByText(SAMPLE_POSITIONS.disclaimer)).toBeTruthy();

    const toggle = screen.getByTestId("portfolio-room-bot-read-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    expect(fetchSpy).toHaveBeenCalled();
  });

  it("surfaces server field-level validation errors verbatim on invalid CSV import", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions")) {
        return jsonResponse(SAMPLE_POSITIONS);
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [], next_cursor: null, total: 0 });
      }
      if (url.includes("/api/v1/portfolio/imports") && init?.method === "POST") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/validation-error",
            title: "Validation failed",
            status: 400,
            code: "validation_error",
            detail:
              "Request validation failed; field identifiers and safe messages are listed in errors.",
            instance: "/api/v1/portfolio/imports",
            errors: [
              {
                field: "holdings_csv",
                code: "invalid_row",
                message: "row 2: negative market_value is not permitted",
              },
            ],
          },
          400,
          "application/problem+json",
        );
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    await screen.findByText("$100,000.00");
    fireEvent.change(screen.getByTestId("portfolio-csv-textarea"), {
      target: { value: "symbol,asset_class,quantity,market_value,currency\nAAPL,single_name_equity,1,-50,USD" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Import CSV" }));

    const alert = await screen.findByTestId("portfolio-error-banner");
    expect(alert.textContent).toContain("holdings_csv");
    expect(alert.textContent).toContain("row 2: negative market_value is not permitted");
  });

  it("handles HTTP 409 stale_revision conflicts by focusing Refresh portfolio", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions") && (!init?.method || init.method === "GET")) {
        return jsonResponse(SAMPLE_POSITIONS);
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [], next_cursor: null, total: 0 });
      }
      if (url.includes("/api/v1/portfolio/positions") && init?.method === "PUT") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/portfolio-conflict",
            title: "Conflict",
            status: 409,
            code: "stale_revision",
            detail: "The portfolio update could not be completed because of a conflict.",
            instance: "/api/v1/portfolio/positions",
          },
          409,
          "application/problem+json",
        );
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    await screen.findByText("$100,000.00");
    fireEvent.click(screen.getByRole("button", { name: "Save changes" }));

    const banner = await screen.findByTestId("portfolio-conflict-banner");
    expect(banner.textContent).toContain("Another update changed this portfolio");
    await waitFor(() => {
      expect(document.activeElement).toBe(
        screen.getByRole("button", { name: "Refresh portfolio" }),
      );
    });
  });

  it("rejects blank or invalid numeric inputs before saving and accepts optional-omitted positions", async () => {
    let putCalled = false;
    const omittedOptionals: PortfolioPositionsResponse = {
      ...SAMPLE_POSITIONS,
      positions: [
        {
          symbol: "NVDA",
          name: "NVIDIA Corp.",
          asset_class: "single_name_equity",
          shares: 140,
          market_value_cents: 1932000,
          last_price_cents: 13800,
          weight_tenths_pct: 193,
          weight_display: "19.3%",
          cap_eligible: true,
          cap_status: "over_cap",
        },
      ],
    };
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions") && (!init?.method || init.method === "GET")) {
        return jsonResponse(omittedOptionals);
      }
      if (url.includes("/api/v1/portfolio/positions") && init?.method === "PUT") {
        putCalled = true;
        return jsonResponse(omittedOptionals);
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [], next_cursor: null, total: 0 });
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    await screen.findByText("$100,000.00");
    const sharesInput = await screen.findByLabelText("Shares");
    fireEvent.change(sharesInput, { target: { value: "" } });
    fireEvent.change(screen.getByLabelText("Cost basis (cents)"), { target: { value: "$15,400" } });
    fireEvent.click(screen.getByRole("button", { name: "Save changes" }));

    const alert = await screen.findByTestId("portfolio-error-banner");
    expect(alert.textContent).toContain("positions[0].shares");
    expect(alert.textContent).toContain("positions[0].cost_basis_cents");
    expect(putCalled).toBe(false);
  });

  it("clears previously loaded private holdings when refresh returns HTTP 403", async () => {
    let getCount = 0;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions")) {
        getCount += 1;
        if (getCount === 1) return jsonResponse(SAMPLE_POSITIONS);
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/forbidden",
            title: "Forbidden",
            status: 403,
            code: "forbidden",
            detail: "Owner access is required.",
            instance: "/api/v1/portfolio/positions",
          },
          403,
          "application/problem+json",
        );
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [], next_cursor: null, total: 0 });
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    expect(await screen.findByText("$100,000.00")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Refresh portfolio" }));
    await waitFor(() => {
      expect(screen.queryByText("$100,000.00")).toBeNull();
    });
    expect(screen.getByTestId("portfolio-error-banner").textContent).toContain(
      "Owner access is required",
    );
  });

  it("preserves HTTP 409 mode_conflict detail on CSV import and clears holdings on 403 save", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions") && (!init?.method || init.method === "GET")) {
        return jsonResponse(SAMPLE_POSITIONS);
      }
      if (url.includes("/api/v1/portfolio/imports") && init?.method === "POST") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/portfolio-import-conflict",
            title: "Conflict",
            status: 409,
            code: "mode_conflict",
            detail: "The portfolio import could not be completed because of a conflict.",
            instance: "/api/v1/portfolio/imports",
          },
          409,
          "application/problem+json",
        );
      }
      if (url.includes("/api/v1/portfolio/positions") && init?.method === "PUT") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/forbidden",
            title: "Forbidden",
            status: 403,
            code: "forbidden",
            detail: "Owner access is required.",
            instance: "/api/v1/portfolio/positions",
          },
          403,
          "application/problem+json",
        );
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [], next_cursor: null, total: 0 });
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    await screen.findByText("$100,000.00");
    fireEvent.click(screen.getByRole("button", { name: "Import CSV" }));
    const conflict = await screen.findByTestId("portfolio-conflict-banner");
    expect(conflict.textContent).toContain(
      "The portfolio import could not be completed because of a conflict.",
    );

    fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => {
      expect(screen.queryByText("$100,000.00")).toBeNull();
    });
    expect(screen.getByTestId("portfolio-error-banner").textContent).toContain(
      "Owner access is required",
    );
  });

  it("updates permitted_room_ids via the ServiceBinding API when toggling bot read access", async () => {
    let patchedBody: Record<string, unknown> | null = null;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = String(input);
      if (url.includes("/api/v1/portfolio/positions")) {
        return jsonResponse(SAMPLE_POSITIONS);
      }
      if (url.includes("/api/v1/me/services/svc_portfolio_01") && init?.method === "PATCH") {
        patchedBody = JSON.parse(String(init.body));
        return jsonResponse({
          ...SAMPLE_BINDING,
          revision: 2,
          permitted_room_ids: ["room_night_wire"],
        });
      }
      if (url.includes("/api/v1/me/services")) {
        return jsonResponse({ principal_id: "usr_owner_01", items: [SAMPLE_BINDING], next_cursor: null, total: 1 });
      }
      return jsonResponse({});
    });

    render(
      <PortfolioCapsDialog
        roomId="room_night_wire"
        roomTitle="Night Wire"
        mode="live"
        dismiss={vi.fn()}
      />,
    );

    const toggle = (await screen.findByTestId("portfolio-room-bot-read-toggle")) as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    await waitFor(() => expect(toggle.disabled).toBe(false));

    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(true));
    expect(patchedBody).toMatchObject({
      expected_revision: 1,
      permitted_room_ids: ["room_night_wire"],
    });
  });
});
