import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotCapabilityBadge, type BadgeBotSummary } from "../src/components/BotCapabilityBadge";
import { RoomInspector } from "../src/components/RoomInspector";
import { RoomsRail, type RailRoomMember, type RailRoomSummary } from "../src/components/RoomsRail";
import { DeskRail, type DeskRailParticipant } from "../src/nightwire/DeskRail";
import { Masthead } from "../src/nightwire/Masthead";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const NIGHTWIRE_DIR = resolve(WEB_ROOT, "src/nightwire");
const STYLES_DIR = resolve(WEB_ROOT, "src/styles");

interface Rgba {
  readonly r: number;
  readonly g: number;
  readonly b: number;
  readonly a: number;
}

function parseTokens(css: string): ReadonlyMap<string, string> {
  const map = new Map<string, string>();
  for (const match of css.matchAll(/(--nw-[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
    map.set(match[1]!, match[2]!.trim());
  }
  return map;
}

function parseColor(value: string): Rgba {
  const hexMatch = /^#([0-9a-fA-F]{6})$/.exec(value.trim());
  if (hexMatch) {
    const hex = hexMatch[1]!;
    return {
      r: Number.parseInt(hex.slice(0, 2), 16),
      g: Number.parseInt(hex.slice(2, 4), 16),
      b: Number.parseInt(hex.slice(4, 6), 16),
      a: 1,
    };
  }
  const rgbaMatch =
    /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/.exec(
      value.trim(),
    );
  if (rgbaMatch) {
    return {
      r: Number(rgbaMatch[1]),
      g: Number(rgbaMatch[2]),
      b: Number(rgbaMatch[3]),
      a: rgbaMatch[4] === undefined ? 1 : Number(rgbaMatch[4]),
    };
  }
  throw new Error(`Unsupported color token value: ${value}`);
}

function compositeOver(fg: Rgba, bg: Rgba): Rgba {
  const alpha = fg.a + bg.a * (1 - fg.a);
  if (alpha === 0) {
    return { r: 0, g: 0, b: 0, a: 0 };
  }
  return {
    r: (fg.r * fg.a + bg.r * bg.a * (1 - fg.a)) / alpha,
    g: (fg.g * fg.a + bg.g * bg.a * (1 - fg.a)) / alpha,
    b: (fg.b * fg.a + bg.b * bg.a * (1 - fg.a)) / alpha,
    a: alpha,
  };
}

function relativeLuminance(c: Rgba): number {
  const lin = (channel: number): number => {
    const s = channel / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
}

function contrastRatio(fg: Rgba, bg: Rgba): number {
  const effectiveFg = fg.a < 1 ? compositeOver(fg, bg) : fg;
  const l1 = relativeLuminance(effectiveFg);
  const l2 = relativeLuminance(bg);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

/**
 * Structural ARIA invariant checker covering WCAG 2.2 / axe-core rules:
 * - No generic `<div>` / `<span>` / `<p>` with `aria-label` or `aria-labelledby` lacking a `role`.
 * - Every `[role="tablist"]` contains strictly `[role="tab"]` direct element children.
 * - Every `[role="tab"][aria-controls]` resolves to an existing `[role="tabpanel"]` whose
 *   `aria-labelledby` matches the tab's `id`.
 * - Every `<ul>`, `<ol>`, and `[role="list"]` contains strictly `<li>` or `[role="listitem"]`
 *   direct element children.
 */
function assertStructuralAriaIntegrity(container: HTMLElement): void {
  const genericNamed = container.querySelectorAll(
    "div[aria-label]:not([role]), div[aria-labelledby]:not([role]), span[aria-label]:not([role]), span[aria-labelledby]:not([role]), p[aria-label]:not([role]), p[aria-labelledby]:not([role])",
  );
  expect(
    Array.from(genericNamed).map((el) => el.outerHTML.slice(0, 120)),
    "Generic elements must not carry aria-label/aria-labelledby without a valid ARIA role",
  ).toEqual([]);

  const tablists = container.querySelectorAll('[role="tablist"]');
  for (const tablist of tablists) {
    const children = Array.from(tablist.children);
    expect(children.length, "role=tablist must have at least one tab child").toBeGreaterThan(0);
    for (const child of children) {
      expect(
        child.getAttribute("role"),
        `Non-tab child inside role="tablist": ${child.outerHTML.slice(0, 120)}`,
      ).toBe("tab");
      const controlsId = child.getAttribute("aria-controls");
      if (controlsId) {
        const panel = container.querySelector(`#${CSS.escape(controlsId)}`);
        expect(panel, `Tab aria-controls="${controlsId}" must resolve`).not.toBeNull();
        expect(panel!.getAttribute("role")).toBe("tabpanel");
        if (child.id) {
          expect(panel!.getAttribute("aria-labelledby")).toBe(child.id);
        }
      }
    }
  }

  const lists = container.querySelectorAll('ul, ol, [role="list"]');
  for (const list of lists) {
    for (const child of Array.from(list.children)) {
      const isListItem =
        child.tagName === "LI" || child.getAttribute("role") === "listitem";
      expect(
        isListItem,
        `Invalid direct child inside list: ${child.outerHTML.slice(0, 120)}`,
      ).toBe(true);
    }
  }
}

afterEach(() => {
  cleanup();
});

describe("T1002: CSS consolidation onto nightwire/tokens.css (D002)", () => {
  const legacyRoomsCss = readFileSync(resolve(STYLES_DIR, "rooms.css"), "utf8");
  const nightwireRoomsCss = readFileSync(resolve(NIGHTWIRE_DIR, "rooms.css"), "utf8");
  const tokensCss = readFileSync(resolve(NIGHTWIRE_DIR, "tokens.css"), "utf8");
  const layoutCss = readFileSync(resolve(NIGHTWIRE_DIR, "layout.css"), "utf8");
  const deskRailCss = readFileSync(resolve(NIGHTWIRE_DIR, "desk-rail.css"), "utf8");
  const sideRailCss = readFileSync(resolve(NIGHTWIRE_DIR, "side-rail.css"), "utf8");
  const wireCss = readFileSync(resolve(NIGHTWIRE_DIR, "wire.css"), "utf8");

  it("eliminates competing :root token declarations from styles/rooms.css and consolidates onto nightwire/rooms.css + tokens.css", () => {
    expect(legacyRoomsCss).not.toMatch(/:root\s*\{/);
    expect(legacyRoomsCss).not.toMatch(/--(?:bg|surface|text|accent)\s*:/);
    expect(legacyRoomsCss).toContain('@import "../nightwire/tokens.css";');
    expect(legacyRoomsCss).toContain('@import "../nightwire/rooms.css";');

    expect(nightwireRoomsCss).not.toMatch(/:root\s*\{/);
    expect(nightwireRoomsCss).not.toMatch(/--(?:bg|surface|text|accent)\s*:/);
    expect(nightwireRoomsCss).toContain("var(--nw-canvas)");
    expect(nightwireRoomsCss).toContain("var(--nw-masthead)");
    expect(nightwireRoomsCss).toContain("var(--nw-accent)");
    expect(layoutCss).toContain('@import "./rooms.css";');
  });

  it("preserves flat ink-on-canvas geometry (0px radii, zero shadows/gradients/glass) across all consolidated Night Wire stylesheets", () => {
    for (const [name, content] of [
      ["tokens.css", tokensCss],
      ["layout.css", layoutCss],
      ["desk-rail.css", deskRailCss],
      ["side-rail.css", sideRailCss],
      ["wire.css", wireCss],
      ["rooms.css", nightwireRoomsCss],
    ] as const) {
      expect(content, `${name} must not declare shadows`).not.toMatch(
        /box-shadow|text-shadow|drop-shadow/i,
      );
      expect(content, `${name} must not declare gradients`).not.toMatch(
        /(?:linear|radial|conic)-gradient\s*\(/i,
      );
      expect(content, `${name} must not declare backdrop-filter`).not.toMatch(/backdrop-filter/i);
    }
  });
});

describe("T1002: Night Wire v2 fold budgets, mobile <= 108px composer, >= 36px touch targets & 320px reflow", () => {
  const tokensCss = readFileSync(resolve(NIGHTWIRE_DIR, "tokens.css"), "utf8");
  const layoutCss = readFileSync(resolve(NIGHTWIRE_DIR, "layout.css"), "utf8");
  const deskRailCss = readFileSync(resolve(NIGHTWIRE_DIR, "desk-rail.css"), "utf8");
  const sideRailCss = readFileSync(resolve(NIGHTWIRE_DIR, "side-rail.css"), "utf8");
  const wireCss = readFileSync(resolve(NIGHTWIRE_DIR, "wire.css"), "utf8");
  const roomsCss = readFileSync(resolve(NIGHTWIRE_DIR, "rooms.css"), "utf8");
  const tokens = parseTokens(tokensCss);

  it("keeps shell flex-safe, wraps .nightwire-agent-act naturally, and tightens right-rail mandate/ledger rhythm", () => {
    // Flex-safe shell height so hidden/degraded runtime banners never clip composer
    expect(layoutCss).toMatch(/\.nightwire-app\s*\{[^}]*flex:\s*1 1 auto;[^}]*height:\s*100%;[^}]*min-height:\s*0;/s);

    // Natural wrapping on desk-rail status lines (no ellipsis truncation)
    const agentActTextRule = Array.from(deskRailCss.matchAll(/\.nightwire-agent-act-text\s*\{([^}]+)\}/g), match => match[1]).join(" ");
    expect(agentActTextRule).toContain("white-space: normal;");
    expect(agentActTextRule).toContain("overflow-wrap: anywhere;");
    expect(agentActTextRule).not.toMatch(/white-space:\s*nowrap|text-overflow:\s*ellipsis/);

    // A long mandate must be allowed to wrap at any width.
    expect(sideRailCss).toMatch(/\.nightwire-mandate-status-wrap\s*\{[^}]*line-height: 1\.36/);
    expect(sideRailCss).not.toMatch(/\.nightwire-mandate-status[^{]*\{[^}]*white-space:\s*nowrap/);
    expect(layoutCss).toMatch(/\.nightwire-grid\s*\{[^}]*overflow-wrap:\s*anywhere;/);

    // Tightened right-rail panel and ledger row padding for 1440x900 fit
    expect(sideRailCss).toMatch(/\.nightwire-panel\s*\{[^}]*padding:\s*13px 0;/s);
    expect(sideRailCss).toMatch(/\.nightwire-ledger-row\s*\{[^}]*padding:\s*3px 0;/s);
  });

  it("enforces <= 108px (96px target) mobile sticky composer, >= 36px touch targets, 320px reflow, and masthead-relative toasts", () => {
    expect(tokens.get("--nw-touch-min")).toBe("36px");
    expect(tokens.get("--nw-mobile-composer-max")).toBe("108px");
    expect(tokens.get("--nw-mobile-composer-target")).toBe("96px");
    expect(tokens.get("--nw-toast-top")).toBe("calc(var(--nw-masthead-height) + 8px)");

    // Toast notifications anchor below the masthead, right: 18px (never overlapping SEND button)
    expect(layoutCss).toMatch(/\.nightwire-toast\s*\{[^}]*position:\s*fixed;[^}]*top:\s*var\(--nw-toast-top\);[^}]*right:\s*18px;/s);
    expect(roomsCss).toMatch(/\.tq-toast\s*\{[^}]*position:\s*fixed;[^}]*top:\s*var\(--nw-toast-top\);[^}]*right:\s*18px;/s);

    // Collapsed examples share one row with the current starter. Never clamp alerts or mentions.
    const deskMobile = layoutCss.slice(layoutCss.indexOf("@media (max-width: 880px)"));
    expect(deskMobile).toContain(".nightwire-grid { grid-template-columns: 100%; }");
    expect(deskMobile).toContain("grid-area: 2/1/3/-1;");
    expect(deskMobile).toMatch(/\.nightwire-ask-zone\s*\{[^}]*padding: 2px 14px 8px;/);
    expect(layoutCss).not.toMatch(/\.nightwire-ask-zone\s*\{[^}]*max-height:/);
    expect(wireCss).toContain('.nightwire-chips[data-open="false"] .nightwire-chip:not(.is-on) { display: none; }');
    expect(wireCss).toMatch(/\.nightwire-ask-input\s*\{[^}]*min-height: var\(--nw-touch-min\);/);
    expect(wireCss).toMatch(/\.nightwire-ask-send\s*\{[^}]*min-width: 36px;[^}]*height: 36px;/);

    // Mobile room navigation and room name occupy independent rows.
    const roomsMobile = roomsCss.slice(roomsCss.indexOf("@media (max-width: 768px)"));
    expect(roomsMobile).toContain("grid-template-columns: 1fr auto;");
    expect(roomsMobile).toContain("grid-area: 2/1/3/-1;");
    expect(roomsMobile).toContain("min-width: 36px; min-height: 36px;");
    expect(roomsMobile).toMatch(/\.tq-rooms-composer-dock\s*\{[^}]*padding: 8px 14px;/);
    expect(roomsCss).not.toMatch(/\.tq-rooms-composer-dock\s*\{[^}]*max-height:/);
    expect(roomsCss).toContain(".tq-rooms-grid--mobile { grid-template-columns: minmax(0, 1fr); }");

    // Tool identifiers in receipts, approvals and bot details must wrap.
    expect(roomsCss).toMatch(/\.tq-detail-row dd\s*\{[^}]*overflow-wrap:\s*anywhere;/);
    for (const component of ["ToolReceiptCard", "ToolApprovalCard", "BotCapabilityBadge"]) {
      const source = readFileSync(resolve(NIGHTWIRE_DIR, "../components", component + ".tsx"), "utf8");
      expect(source).toContain('overflowWrap: "anywhere"');
    }
  });

  it("provides Night Wire v2 chat stream, collapsed thread, jump pill, mention, rebrief delta, and visible PRIVACY classes", () => {
    for (const selector of [
      ".nightwire-masthead-privacy",
      ".nightwire-masthead-privacy-count",
      ".nightwire-menu-toggle",
      ".nightwire-pin-pill",
      ".nightwire-show-inspector",
    ]) {
      expect(layoutCss).toContain(selector);
    }

    for (const selector of [
      ".nightwire-rail-tabs",
      ".nightwire-rail-tablist",
      ".nightwire-rail-new-btn",
      ".nightwire-agent-spec-btn",
    ]) {
      expect(deskRailCss).toContain(selector);
    }

    for (const selector of [
      ".nightwire-thread-bar",
      ".nightwire-thread-count",
      ".nightwire-thread-dissent",
      ".nightwire-new-reply-pill",
      ".nightwire-reply-preview",
      ".nightwire-mention-popover",
      ".nightwire-mention-preview",
      ".nightwire-delta-table",
      ".nightwire-analysis-toggle",
    ]) {
      expect(wireCss).toContain(selector);
    }

    expect(roomsCss).toContain(".tq-chat-reply-btn");
    expect(roomsCss).not.toMatch(/\.(tq-icon-btn|tq-chat-reply-btn)\s*\{[^}]*opacity:\s*0?\./);
    const reduced = layoutCss.slice(layoutCss.indexOf("@media (prefers-reduced-motion: reduce)"));
    expect(reduced).toContain("animation-duration: 0.001ms !important;");
    expect(reduced).toMatch(/\.nightwire-dispatch\s*\{[^}]*animation: none;/);
    expect(reduced).toMatch(/\.nightwire-dot-reading\s*\{[^}]*animation: none;/);
  });

  it("proves WCAG 2.2 AA (>= 4.5:1) contrast on all Night Wire v2 color pairs in tokens.css", () => {
    const tokenColor = (name: string): Rgba => {
      const raw = tokens.get(name);
      expect(raw, `Missing token ${name}`).toBeDefined();
      return parseColor(raw!);
    };

    const pairs: ReadonlyArray<readonly [string, Rgba, Rgba]> = [
      ["--nw-ink on --nw-canvas", tokenColor("--nw-ink"), tokenColor("--nw-canvas")],
      ["--nw-muted on --nw-canvas", tokenColor("--nw-muted"), tokenColor("--nw-canvas")],
      ["--nw-muted on --nw-rail-bg", tokenColor("--nw-muted"), tokenColor("--nw-rail-bg")],
      ["--nw-muted on --nw-panel-bg", tokenColor("--nw-muted"), tokenColor("--nw-panel-bg")],
      ["--nw-muted on --nw-card-bg", tokenColor("--nw-muted"), tokenColor("--nw-card-bg")],
      ["--nw-muted on --nw-agent-selected-bg", tokenColor("--nw-muted"), tokenColor("--nw-agent-selected-bg")],
      ["--nw-masthead-ink on --nw-masthead", tokenColor("--nw-masthead-ink"), tokenColor("--nw-masthead")],
      ["--nw-accent on --nw-mast-privacy-bg (Privacy hover)", tokenColor("--nw-accent"), tokenColor("--nw-mast-privacy-bg")],
      ["--nw-system-blue on --nw-blue-card-bg", tokenColor("--nw-system-blue"), tokenColor("--nw-blue-card-bg")],
      ["--nw-positive-green on --nw-green-card-bg", tokenColor("--nw-positive-green"), tokenColor("--nw-green-card-bg")],
      ["--nw-dissent-ink on --nw-red-card-bg", tokenColor("--nw-dissent-ink"), tokenColor("--nw-red-card-bg")],
      ["--nw-ink on --nw-toast-bg", tokenColor("--nw-ink"), tokenColor("--nw-toast-bg")],
      ["--nw-action-ink on --nw-positive-green", tokenColor("--nw-action-ink"), tokenColor("--nw-positive-green")],
    ];

    for (const [label, fg, bg] of pairs) {
      const ratio = contrastRatio(fg, bg);
      expect(ratio, `${label} contrast ${ratio.toFixed(2)}:1 must be >= 4.5:1`).toBeGreaterThanOrEqual(4.5);
    }
  });
});

describe("T1002: Structural ARIA integrity across masthead, rails, inspector, and capability badges", () => {
  const sampleParticipants: readonly DeskRailParticipant[] = [
    {
      principal_id: "bot_atlas",
      kind: "bot",
      display_name: "ATLAS",
      role: "bot",
      specialty: "Lead synthesis",
      status: "active",
      callsign: "ATLAS",
      mark: "A",
      activity: "Filed Brief v1 · 0.9s",
      activity_status: "ready",
    },
    {
      principal_id: "bot_vigil",
      kind: "bot",
      display_name: "VIGIL",
      role: "bot",
      specialty: "Risk officer",
      status: "active",
      callsign: "VIGIL",
      mark: "V",
      activity: "Awaiting tax-lot approval",
      activity_status: "dissent",
    },
  ];

  const sampleRooms: readonly RailRoomSummary[] = [
    {
      room_id: "room_nw",
      title: "Night Wire",
      role: "owner",
      room_role: "owner",
      room_kind: "persistent",
      room_status: "active",
    },
  ];

  const sampleMembers: readonly RailRoomMember[] = [
    {
      principal_id: "usr_owner",
      kind: "human",
      display_name: "You",
      room_role: "owner",
      status: "active",
    },
    {
      principal_id: "bot_vigil",
      kind: "bot",
      display_name: "VIGIL",
      handle: "@VIGIL",
      room_role: "member",
      status: "active",
      specialty: "Risk officer",
      availability_status: "awaiting_approval",
    },
  ];

  const sampleBot: BadgeBotSummary = {
    bot_id: "bot_vigil",
    principal_id: "bot_vigil",
    status: "active",
    current_version: 1,
    revision: 2,
    updated_at: "2026-12-22T22:41:00Z",
    definition: {
      bot_id: "bot_vigil",
      version: 1,
      operator_principal_id: "usr_owner",
      display_name: "VIGIL",
      role: "Risk officer",
      instructions_summary: "Reviews concentration and tax-lot drag.",
      instructions_digest: "sha256:abc123",
      harness_id: "harness_local",
      model_selection: { provider_alias: "anvil", model_id: "llm.primary" },
      declared_capabilities: ["read_room_context", "inspect_portfolio"],
      required_tools: ["connector.brokerage_lots.read_tax_basis"],
      processing_policy: {
        default_destination: { kind: "local", endpoint_id: "local-default" },
        allowed_local_endpoints: ["local-default"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      created_at: "2026-12-22T22:00:00Z",
    },
    effective_permissions: {
      room_id: "room_nw",
      policy_revision: 3,
      granted_capabilities: ["read_room_context", "inspect_portfolio"],
      denied_capabilities: ["delegate_handoff"],
      allowed_tool_ids: ["connector.brokerage_lots.read_tax_basis"],
      effective_processing_policy: {
        default_destination: { kind: "local", endpoint_id: "local-default" },
        allowed_local_endpoints: ["local-default"],
        selected_external_destinations: [],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
      },
      personal_resource_access_granted: true,
      private_publish_permission_granted: false,
    },
  };

  it("renders Masthead, DeskRail, RoomsRail, RoomInspector, and BotCapabilityBadge with zero ARIA structural defects", () => {
    const { container } = render(
      <div>
        <Masthead panel="wire" mode="synthetic" onChangePanel={vi.fn()} />
        <DeskRail
          participants={sampleParticipants}
          filedCount={4}
          selectedAgentId={null}
          onSelectAgent={vi.fn()}
          sessionId="04-C7A"
          openedAt="2026-12-22T22:41:12Z"
        />
        <RoomsRail
          rooms={sampleRooms}
          activeRoomId="room_nw"
          onSelectRoom={vi.fn()}
          members={sampleMembers}
          onOpenCreateRoom={vi.fn()}
          onOpenInvite={vi.fn()}
        />
        <RoomInspector
          roomProfile="night_wire"
          activeTab="overview"
          onSelectTab={vi.fn()}
          selectedMessage={{
            contribution_id: "c1",
            title: "Tax-lot warning",
            summary: "Holding sits 7.1 pts over cap.",
            body: "Holding sits 7.1 pts over cap.",
            author_display_name: "VIGIL",
            dissent: true,
            evidence_ids: ["ev_1"],
            created_at: "2026-12-22T22:42:16Z",
          }}
          briefing={{
            artifact_id: "brief_1",
            created_at: "2026-12-22T22:41:09Z",
            version: 1,
            title: "Hold the line on Apple",
            lede: "Trim 40 shares ahead of earnings.",
            contributors: [
              {
                principal_id: "bot_atlas",
                display_name: "ATLAS",
              },
            ],
            contribution_ids: ["c1"],
            evidence_ids: ["ev_1"],
            status: "current",
          }}
          verdict={{
            artifact_id: "verd_1",
            verdict: "Hold / Trim 40 sh",
            verdict_code: "TRIM",
            confidence_label: "High",
            stance_label: "Hold / Trim 40 sh",
            move_summary: "Sell 40 AAPL -> T-bill ladder",
            window_label: "Before Thu 16:00 ET close",
            dissent: [
              {
                dissent_id: "d1",
                label: "VIGIL",
                contributor: {
                  principal_id: "bot_vigil",
                  kind: "bot",
                  display_name: "VIGIL",
                },
                position: "Upside risk",
                rationale: "Services margin above 76% leaves upside behind.",
                evidence_ids: ["ev_1"],
              },
            ],
          }}
          evidence={[
            {
              evidence_id: "ev_1",
              room_id: "room_nw",
              source_name: "LOCAL",
              source_kind: "portfolio",
              title: "Positions snapshot",
              locator: "book://local/positions",
              excerpt: "AAPL weight 22.1% vs 15% cap.",
              observation_time: "2026-12-22T22:00:00Z",
              retrieved_at: "2026-12-22T22:40:00Z",
            },
          ]}
          toolReceipts={[]}
          ledger={null}
          book={null}
        />
        <BotCapabilityBadge
          bot={sampleBot}
          defaultExpanded={true}
          activeRuns={[
            {
              run_id: "run_1",
              turn_id: "turn_1",
              bot_id: "bot_vigil",
              status: "awaiting_approval",
              revision: 1,
              execution_generation: 1,
            },
          ]}
        />
      </div>,
    );

    assertStructuralAriaIntegrity(container);

    // Verify upgraded landmark/group roles and long tool ID wrapping
    expect(screen.getByRole("group", { name: "Status dot legend" })).toBeTruthy();
    expect(screen.getByRole("region", { name: "Server-authored verdict" })).toBeTruthy();
    expect(screen.getByRole("region", { name: "Active tasks for VIGIL" })).toBeTruthy();
    expect(screen.getByRole("group", { name: "Inspected message evidence" })).toBeTruthy();
    expect(screen.getByRole("group", { name: "Synthesis evidence links" })).toBeTruthy();

    const longToolCode = screen.getByText("connector.brokerage_lots.read_tax_basis");
    expect(longToolCode.style.overflowWrap).toBe("anywhere");
  });
});
