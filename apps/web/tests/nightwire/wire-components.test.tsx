import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { components } from "../../src/api/schema";
import { AskZone, type AskZoneSubmitPayload } from "../../src/nightwire/AskZone";
import { DispatchStack } from "../../src/nightwire/DispatchStack";
import { LedeCard, QuestionBlock, WireTopBar } from "../../src/nightwire/LedeCard";
import {
  extractMentionTokens,
  formatWireUtcTimestamp,
  parseAddressedMentions,
  resolveMentionedParticipants,
} from "../../src/nightwire/mentions";

type RoomSnapshot = components["schemas"]["RoomSnapshot"];
type BriefingArtifact = components["schemas"]["BriefingArtifact"];
type VerdictArtifact = components["schemas"]["VerdictArtifact"];
type Contribution = components["schemas"]["Contribution"];
type Problem = components["schemas"]["Problem"];

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const WIRE_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/wire.css");
const SNAPSHOT_FIXTURE_PATH = resolve(REPO_ROOT, "contracts/examples/night-wire-snapshot.json");

const SNAPSHOT_FIXTURE = JSON.parse(readFileSync(SNAPSHOT_FIXTURE_PATH, "utf8")) as RoomSnapshot;

const CURRENT_BRIEFING = SNAPSHOT_FIXTURE.artifacts.find(
  (artifact): artifact is BriefingArtifact => artifact.kind === "briefing",
)!;

const CURRENT_VERDICT = SNAPSHOT_FIXTURE.artifacts.find(
  (artifact): artifact is VerdictArtifact => artifact.kind === "verdict",
)!;

const PRIOR_BRIEFING_V1: BriefingArtifact = {
  ...CURRENT_BRIEFING,
  artifact_id: "brief_nw_0001_prior",
  revision: 1,
  version: 1,
  status: "superseded",
  supersedes: null,
  created_at: "2026-12-22T22:41:10Z",
  title: "Balanced cap briefing before mandate shift.",
  lede: "Prior balanced-mandate lede preserved intact for side-by-side comparison.",
};

const UPDATED_BRIEFING_V2: BriefingArtifact = {
  ...CURRENT_BRIEFING,
  artifact_id: "brief_nw_0002",
  revision: 2,
  version: 2,
  status: "current",
  supersedes: PRIOR_BRIEFING_V1.artifact_id,
  created_at: "2026-12-22T22:45:00Z",
  title: "The position is the risk; the print is only the trigger.",
  lede: "Apple is 22.1% of the book — 12.1 points over the 10% single-name cap this mandate sets.",
};

const CONSERVATIVE_VERDICT_V2: VerdictArtifact = {
  ...CURRENT_VERDICT,
  artifact_id: "verdict_nw_0002",
  revision: 2,
  status: "current",
  stance_label: "CAP NOW",
  move_summary: "−12.1 pts to 10% · ≈\u00A0$14,750",
  window_label: "before 06 Jan print",
};

const PRIOR_VERDICT_V1: VerdictArtifact = {
  ...CURRENT_VERDICT,
  artifact_id: "verdict_nw_0001_prior",
  revision: 1,
  status: "superseded",
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Night Wire Center Wire CSS invariants (R011 / R014 / D009)", () => {
  it("enforces flat carbon geometry, 0px corners, amber lede frame, continuous amber rail, 21x21 detents, and <=3px reduced-motion safe blur", () => {
    const wireCss = readFileSync(WIRE_CSS_PATH, "utf8");

    expect(wireCss).not.toMatch(/box-shadow|text-shadow|drop-shadow/i);
    expect(wireCss).not.toMatch(/(?:linear|radial|conic)-gradient\s*\(/i);
    expect(wireCss).not.toMatch(/backdrop-filter/i);
    expect(wireCss).not.toMatch(/https?:\/\//i);

    for (const blurMatch of wireCss.matchAll(/blur\(\s*(\d+(?:\.\d+)?)px\s*\)/g)) {
      expect(Number(blurMatch[1])).toBeLessThanOrEqual(3);
    }

    expect(wireCss).toContain("border: 1px solid var(--nw-hairline-amber);");
    expect(wireCss).toContain("background-color: var(--nw-card-bg);");
    expect(wireCss).toContain(".nightwire-dispatch-stack::before");
    expect(wireCss).toContain("width: var(--nw-detent-size);");
    expect(wireCss).toContain("height: var(--nw-detent-size);");
    expect(wireCss).toContain("@media (prefers-reduced-motion: reduce)");
  });

  it("never calls fetch or EventSource from any Center Wire module", () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const eventSourceSpy = vi.fn();
    vi.stubGlobal("EventSource", eventSourceSpy);
    const onSubmit = vi.fn();

    for (const relPath of [
      "src/nightwire/AskZone.tsx",
      "src/nightwire/DispatchStack.tsx",
      "src/nightwire/LedeCard.tsx",
      "src/nightwire/mentions.ts",
    ]) {
      const source = readFileSync(resolve(WEB_ROOT, relPath), "utf8");
      expect(source).not.toMatch(/\bfetch\s*\(|\bnew\s+EventSource\b/);
    }

    render(
      <>
        <WireTopBar threadId="04-C7A" />
        <QuestionBlock
          question="How exposed am I to AAPL into the earnings print?"
          filedAt="2026-12-22T22:41:02Z"
          agentCount={5}
          convenedMs={900}
        />
        <LedeCard
          briefing={CURRENT_BRIEFING}
          verdict={CURRENT_VERDICT}
          evidence={SNAPSHOT_FIXTURE.evidence}
          participants={SNAPSHOT_FIXTURE.participants}
        />
        <DispatchStack
          dispatches={SNAPSHOT_FIXTURE.contributions}
          participants={SNAPSHOT_FIXTURE.participants}
          evidence={SNAPSHOT_FIXTURE.evidence}
          counts={SNAPSHOT_FIXTURE.counts}
        />
        <AskZone
          starters={SNAPSHOT_FIXTURE.starters}
          participants={SNAPSHOT_FIXTURE.participants}
          onSubmit={onSubmit}
        />
      </>,
    );

    expect(fetchSpy).not.toHaveBeenCalled();
    expect(eventSourceSpy).not.toHaveBeenCalled();
    vi.unstubAllGlobals();
  });
});

describe("WireTopBar & QuestionBlock (R014)", () => {
  it("renders THE WIRE, THREAD id, presentation filter label, and THE QUESTION metadata", () => {
    const { rerender } = render(
      <>
        <WireTopBar threadId="04-C7A" />
        <QuestionBlock
          question="How exposed am I to AAPL into the earnings print?"
          filedAt="2026-12-22T22:41:02Z"
          agentCount={5}
          convenedMs={900}
        />
      </>,
    );

    expect(screen.getByText("The wire")).toBeTruthy();
    expect(screen.getByText("THREAD 04-C7A")).toBeTruthy();
    expect(screen.getByText("Filter · All agents")).toBeTruthy();
    expect(screen.getByText("The question")).toBeTruthy();
    expect(screen.getByText("How exposed am I to AAPL into the earnings print?")).toBeTruthy();
    expect(screen.getByText("filed 22:41:02 UTC · 5 agents convened · 0.9s")).toBeTruthy();

    rerender(
      <>
        <WireTopBar threadId="04-C7A" activeFilterLabel="VIGIL" />
        <QuestionBlock
          question="How exposed am I to AAPL into the earnings print?"
          filedAt="2026-12-22T22:41:02Z"
          agentCount={5}
          status="rebriefing"
          rebriefedMandateLabel="Conservative"
        />
      </>,
    );

    expect(screen.getByText("Agent filter · VIGIL")).toBeTruthy();
    expect(
      screen.getByText("filed 22:41:02 UTC · re-briefing for conservative mandate…"),
    ).toBeTruthy();

    rerender(
      <QuestionBlock
        question="Failed thread"
        filedAt="2026-12-22T22:41:02Z"
        agentCount={5}
        convenedMs={900}
        status="failed"
      />,
    );
    expect(screen.getByText("filed 22:41:02 UTC · filing failed")).toBeTruthy();
    expect(screen.queryByText(/agents convened/)).toBeNull();

    rerender(
      <QuestionBlock
        question="Idle thread"
        agentCount={5}
        convenedMs={900}
        status="idle"
      />,
    );
    expect(screen.queryByText(/agents convened/)).toBeNull();
    expect(formatWireUtcTimestamp("2026-02-30T12:00:00Z")).toBe("—");
  });
});

describe("LedeCard (AC 1 / R014 / D004 / D007)", () => {
  it("renders amber-framed card, slug row, Spectral headline, serif body, 3-col VerdictStrip with non-breaking spaces, inline red DISSENT bar, expandable blue-ruled source chips, and verbatim foot_note", () => {
    const { container } = render(
      <LedeCard
        briefing={CURRENT_BRIEFING}
        verdict={CURRENT_VERDICT}
        evidence={SNAPSHOT_FIXTURE.evidence}
        participants={SNAPSHOT_FIXTURE.participants}
      />,
    );

    const ledeSection = container.querySelector("section.nightwire-lede");
    expect(ledeSection).not.toBeNull();

    // Slug row
    expect(screen.getByText("Atlas")).toBeTruthy();
    expect(screen.getByText("desk chief")).toBeTruthy();
    expect(screen.getByText("the lede")).toBeTruthy();
    expect(screen.getByText("22:42:11 UTC · High confidence")).toBeTruthy();

    // Headline and serif body
    expect(
      screen.getByRole("heading", {
        level: 2,
        name: "The position is the risk; the print is only the trigger.",
      }),
    ).toBeTruthy();
    expect(screen.getByText(CURRENT_BRIEFING.lede)).toBeTruthy();

    // 3-column Verdict Strip preserving non-breaking spaces in THE MOVE
    const verdictStrip = screen.getByRole("group", { name: "Verdict summary" });
    expect(within(verdictStrip).getByText("Stance")).toBeTruthy();
    expect(within(verdictStrip).getByText("HOLD & TRIM")).toBeTruthy();
    expect(within(verdictStrip).getByText("The move")).toBeTruthy();
    const moveEl = verdictStrip.querySelector(".nightwire-verdict-value-move");
    expect(moveEl?.textContent).toBe("−7.1 pts to 15% · ≈\u00A0$8,650");
    expect(moveEl?.textContent).toContain("\u00A0");
    expect(within(verdictStrip).getByText("Window")).toBeTruthy();
    expect(within(verdictStrip).getByText("into strength, before 06 Jan")).toBeTruthy();

    // Inline red-tinted DISSENT bar
    const dissentBar = container.querySelector(".nightwire-dissent-line");
    expect(dissentBar).not.toBeNull();
    expect(within(dissentBar as HTMLElement).getByText("Dissent")).toBeTruthy();
    expect(dissentBar?.textContent).toContain(
      "VIGIL dissents — 22.1% weight, 24.6% 30-day realized vol: a 2σ month is ≈ 3.1% of the book. A cap shift changes the arithmetic, not the single-thesis risk.",
    );

    // Expandable blue-ruled SourceChips (aria-expanded) + verbatim foot_note
    const localChip = screen.getByRole("button", { name: "LOCAL · POSITIONS" });
    const quoteChip = screen.getByRole("button", { name: "FINNHUB · QUOTE" });
    expect(localChip.getAttribute("aria-expanded")).toBe("false");
    expect(quoteChip.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByText(CURRENT_VERDICT.foot_note!)).toBeTruthy();

    fireEvent.click(localChip);
    expect(localChip.getAttribute("aria-expanded")).toBe("true");
    const controlsId = localChip.getAttribute("aria-controls");
    expect(controlsId).toBeTruthy();
    const detailPanel = document.getElementById(controlsId!);
    expect(detailPanel?.className).toContain("nightwire-src-details");
    expect(detailPanel?.textContent).toContain("portfolio-holdings");
    expect(detailPanel?.textContent).toContain("AAPL 120 sh at $224.18");

    // Multiple chips can stay open simultaneously and collapse independently
    fireEvent.click(quoteChip);
    expect(quoteChip.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelectorAll(".nightwire-src-details")).toHaveLength(2);

    fireEvent.click(localChip);
    expect(localChip.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelectorAll(".nightwire-src-details")).toHaveLength(1);
  });

  it("omits the inline DISSENT bar when the verdict has no dissent", () => {
    const verdictNoDissent: VerdictArtifact = {
      ...CURRENT_VERDICT,
      dissent: [],
    };
    const { container } = render(
      <LedeCard
        briefing={CURRENT_BRIEFING}
        verdict={verdictNoDissent}
        evidence={SNAPSHOT_FIXTURE.evidence}
        participants={SNAPSHOT_FIXTURE.participants}
      />,
    );

    expect(container.querySelector(".nightwire-dissent-line")).toBeNull();
  });

  it("provides a briefing version selector to inspect and compare preserved prior briefings (D004)", () => {
    const { container } = render(
      <LedeCard
        briefing={UPDATED_BRIEFING_V2}
        briefings={[PRIOR_BRIEFING_V1, UPDATED_BRIEFING_V2]}
        verdict={CONSERVATIVE_VERDICT_V2}
        verdicts={[PRIOR_VERDICT_V1, CONSERVATIVE_VERDICT_V2]}
        evidence={SNAPSHOT_FIXTURE.evidence}
        participants={SNAPSHOT_FIXTURE.participants}
        isRebriefing
      />,
    );

    const versionGroup = screen.getByRole("group", { name: "Briefing versions" });
    const v2Btn = within(versionGroup).getByRole("button", { name: "v2 · current" });
    const v1Btn = within(versionGroup).getByRole("button", { name: "v1 · prior" });
    const compareBtn = within(versionGroup).getByRole("button", { name: "Compare v1" });

    expect(v2Btn.getAttribute("aria-pressed")).toBe("true");
    expect(v1Btn.getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByText("CAP NOW")).toBeTruthy();
    expect(container.querySelector(".nightwire-verdict-value-move")?.textContent).toBe(
      "−12.1 pts to 10% · ≈\u00A0$14,750",
    );

    // Open comparison panel against superseded v1
    fireEvent.click(compareBtn);
    expect(compareBtn.getAttribute("aria-expanded")).toBe("true");
    const compareRegion = screen.getByLabelText("Prior briefing comparison");
    expect(compareRegion.textContent).toContain("Balanced cap briefing before mandate shift.");
    expect(compareRegion.textContent).toContain("HOLD & TRIM");

    // Switch active view to preserved v1
    fireEvent.click(v1Btn);
    expect(v1Btn.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByText("v1 · superseded")).toBeTruthy();
    expect(
      screen.getByRole("heading", {
        level: 2,
        name: "Balanced cap briefing before mandate shift.",
      }),
    ).toBeTruthy();
    expect(screen.getByText("HOLD & TRIM")).toBeTruthy();
  });

  it("never projects a current or unrelated superseded verdict onto an archived briefing, and handles convening/idle/error states", () => {
    // Current verdict and superseded v1 briefing share revision: 1 — must NOT project current verdict onto v1.
    const currentVerdictSameRev: VerdictArtifact = {
      ...CONSERVATIVE_VERDICT_V2,
      revision: 1,
      status: "current",
    };
    const supersededBriefingV0: BriefingArtifact = {
      ...PRIOR_BRIEFING_V1,
      artifact_id: "brief_nw_0000_older",
      revision: 0,
      version: 0,
      status: "superseded",
    };

    const { container, rerender } = render(
      <LedeCard
        briefing={UPDATED_BRIEFING_V2}
        briefings={[supersededBriefingV0, PRIOR_BRIEFING_V1, UPDATED_BRIEFING_V2]}
        verdict={currentVerdictSameRev}
        verdicts={[PRIOR_VERDICT_V1, currentVerdictSameRev]}
        evidence={SNAPSHOT_FIXTURE.evidence}
        participants={SNAPSHOT_FIXTURE.participants}
      />,
    );

    // Selecting v0 (revision 0) must NOT inherit v1's superseded verdict or v2's current verdict.
    fireEvent.click(screen.getByRole("button", { name: "v0 · prior" }));
    expect(container.querySelector(".nightwire-verdict")).toBeNull();

    // Selecting v1 without historical verdicts when current verdict shares revision: 1 must NOT project current verdict.
    rerender(
      <LedeCard
        briefing={UPDATED_BRIEFING_V2}
        briefings={[PRIOR_BRIEFING_V1, UPDATED_BRIEFING_V2]}
        verdict={currentVerdictSameRev}
        evidence={SNAPSHOT_FIXTURE.evidence}
        participants={SNAPSHOT_FIXTURE.participants}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "v1 · prior" }));
    expect(container.querySelector(".nightwire-verdict")).toBeNull();

    rerender(
      <LedeCard
        briefing={null}
        verdict={null}
        participants={SNAPSHOT_FIXTURE.participants}
        isConvening
      />,
    );
    expect(screen.getByText("The desk is reading…")).toBeTruthy();
    expect(container.querySelector('section.nightwire-lede[aria-busy="true"]')).not.toBeNull();

    rerender(<LedeCard briefing={null} verdict={null} participants={SNAPSHOT_FIXTURE.participants} />);
    expect(screen.getByText("The desk is idle")).toBeTruthy();

    rerender(
      <LedeCard
        briefing={null}
        verdict={null}
        participants={SNAPSHOT_FIXTURE.participants}
        error={{
          type: "https://terminalq.local/problems/unavailable",
          title: "Service unavailable",
          status: 503,
          detail: "The store is temporarily unavailable.",
          code: "store_unavailable",
          instance: "/api/v1/rooms/room_night_wire/submissions",
        }}
      />,
    );
    expect(screen.getByRole("alert").textContent).toContain("Service unavailable");
  });

  it("deduplicates duplicate evidence_ids and explicitly surfaces missing provenance references on LedeCard and DispatchStack", () => {
    const briefingWithDupAndMissing: BriefingArtifact = {
      ...CURRENT_BRIEFING,
      evidence_ids: ["evd_local_positions", "evd_local_positions", "evd_missing_lede"],
    };
    const dispatchWithDupAndMissing: Contribution = {
      ...SNAPSHOT_FIXTURE.contributions[1]!,
      contribution_id: "ctb_dup_missing",
      evidence_ids: ["evd_fred_dgs10", "evd_fred_dgs10", "evd_missing_dispatch"],
    };

    const { container } = render(
      <>
        <LedeCard
          briefing={briefingWithDupAndMissing}
          verdict={CURRENT_VERDICT}
          evidence={SNAPSHOT_FIXTURE.evidence}
          participants={SNAPSHOT_FIXTURE.participants}
        />
        <DispatchStack
          dispatches={[dispatchWithDupAndMissing]}
          participants={SNAPSHOT_FIXTURE.participants}
          evidence={SNAPSHOT_FIXTURE.evidence}
        />
      </>,
    );

    expect(screen.getAllByRole("button", { name: "LOCAL · POSITIONS" })).toHaveLength(1);
    expect(screen.getAllByRole("button", { name: "FRED · DGS10" })).toHaveLength(1);
    expect(screen.getByText("Missing source · evd_missing_lede")).toBeTruthy();
    expect(screen.getByText("Missing source · evd_missing_dispatch")).toBeTruthy();
    expect(container.querySelector('[data-missing-evidence-id="evd_missing_lede"]')).not.toBeNull();
  });

  it("renders an honest scope sheet for unsupported synthetic prompts (D007) without fabricating a verdict", () => {
    const { container } = render(
      <LedeCard
        briefing={null}
        verdict={null}
        participants={SNAPSHOT_FIXTURE.participants}
        filing={{
          submission_id: "sub_nw_unsupported",
          room_id: "room_night_wire",
          status: "unsupported",
          steps: [],
          started_at: "2026-12-22T22:50:00Z",
          completed_at: "2026-12-22T22:50:01Z",
          scope_explanation:
            "Synthetic mode covers three authored scenarios: AAPL earnings, Portfolio drift, and NVDA print across ATLAS, MARA, VIGIL, QUILL, and LEDGER.",
          starter_id: null,
          convened_ms: 1000,
        }}
      />,
    );

    expect(screen.getByText("scope sheet")).toBeTruthy();
    expect(
      screen.getByText(
        "Synthetic mode covers three authored scenarios: AAPL earnings, Portfolio drift, and NVDA print across ATLAS, MARA, VIGIL, QUILL, and LEDGER.",
      ),
    ).toBeTruthy();
    expect(container.querySelector(".nightwire-verdict")).toBeNull();
  });
});

describe("DispatchStack (AC 2 / R014)", () => {
  it("renders continuous rail, 21x21 letter detents (amber filed, red dissent, outline pending), DISSENT tag, latency display, expandable source chips, and Show/Hide query pre blocks only when query != null", () => {
    const pendingDispatch: Contribution = {
      ...SNAPSHOT_FIXTURE.contributions[1]!,
      contribution_id: "ctb_nw_pending",
      order: 8,
      status: "filing",
      dissent: false,
      query: null,
      title: "Pending macro follow-up.",
    };
    const noQueryDispatch: Contribution = {
      ...SNAPSHOT_FIXTURE.contributions[3]!,
      contribution_id: "ctb_nw_no_query",
      order: 9,
      query: null,
      title: "Dispatch without query block.",
    };

    const { container } = render(
      <DispatchStack
        dispatches={[...SNAPSHOT_FIXTURE.contributions, pendingDispatch, noQueryDispatch]}
        participants={SNAPSHOT_FIXTURE.participants}
        evidence={SNAPSHOT_FIXTURE.evidence}
        counts={SNAPSHOT_FIXTURE.counts}
        staggerMode="convene"
      />,
    );

    // Header uses authoritative server counts
    expect(screen.getByText("Dispatches filed")).toBeTruthy();
    expect(screen.getByText("5 filed · 1 dissent")).toBeTruthy();

    // Only kind === "dispatch" cards appear (excludes human message and synthesis)
    const articles = container.querySelectorAll("article.nightwire-dispatch");
    expect(articles).toHaveLength(7);

    // Verify detent states: amber filed (MARA), red dissent (VIGIL), outline pending
    const maraCard = container.querySelector('[data-contribution-id="ctb_nw_0002"]') as HTMLElement;
    const vigilCard = container.querySelector('[data-contribution-id="ctb_nw_0003"]') as HTMLElement;
    const pendingCard = container.querySelector(
      '[data-contribution-id="ctb_nw_pending"]',
    ) as HTMLElement;
    const noQueryCard = container.querySelector(
      '[data-contribution-id="ctb_nw_no_query"]',
    ) as HTMLElement;

    expect(maraCard.className).toContain("is-filed");
    expect(maraCard.querySelector(".nightwire-detent")?.textContent).toBe("M");
    expect(maraCard.querySelector(".nightwire-detent")?.getAttribute("data-detent-state")).toBe(
      "filed",
    );
    expect(maraCard.textContent).toContain("filed 22:41:26 UTC · 14s");

    expect(vigilCard.className).toContain("is-dissent");
    expect(vigilCard.querySelector(".nightwire-detent")?.textContent).toBe("V");
    expect(vigilCard.querySelector(".nightwire-detent")?.getAttribute("data-detent-state")).toBe(
      "dissent",
    );
    expect(within(vigilCard).getByText("Dissent")).toBeTruthy();
    expect(vigilCard.textContent).toContain("filed 22:41:38 UTC · 11s");

    expect(pendingCard.className).toContain("is-pending");
    expect(pendingCard.querySelector(".nightwire-detent")?.getAttribute("data-detent-state")).toBe(
      "pending",
    );
    expect(pendingCard.textContent).toContain("filing…");

    // Expandable source chip inside MARA card
    const fredChip = within(maraCard).getByRole("button", { name: "FRED · DGS10" });
    expect(fredChip.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(fredChip);
    expect(fredChip.getAttribute("aria-expanded")).toBe("true");
    expect(maraCard.querySelector(".nightwire-src-details")?.textContent).toContain(
      "10-year Treasury 4.02%",
    );

    // Show query / Hide query toggle renders mono <pre> block
    const showQueryBtn = within(maraCard).getByRole("button", { name: "Show query" });
    expect(showQueryBtn.getAttribute("aria-expanded")).toBe("false");
    expect(maraCard.querySelector("pre.nightwire-query-block")).toBeNull();

    fireEvent.click(showQueryBtn);
    expect(showQueryBtn.textContent).toBe("Hide query");
    expect(showQueryBtn.getAttribute("aria-expanded")).toBe("true");
    const pre = maraCard.querySelector("pre.nightwire-query-block");
    expect(pre?.textContent).toBe(
      "provider: fred · series: [DGS10, DFF, DTWEXBGS] · window: 2026-12-05..2026-12-19 · cache: miss",
    );

    fireEvent.click(showQueryBtn);
    expect(showQueryBtn.textContent).toBe("Show query");
    expect(maraCard.querySelector("pre.nightwire-query-block")).toBeNull();

    // Dispatch with query == null hides the query button and <pre> block completely
    expect(within(noQueryCard).queryByRole("button", { name: /query/i })).toBeNull();
    expect(noQueryCard.querySelector("pre.nightwire-query-block")).toBeNull();
  });

  it("applies presentation-only agent filtering while preserving authoritative full-thread header counts", () => {
    const { container } = render(
      <DispatchStack
        dispatches={SNAPSHOT_FIXTURE.contributions}
        participants={SNAPSHOT_FIXTURE.participants}
        evidence={SNAPSHOT_FIXTURE.evidence}
        counts={SNAPSHOT_FIXTURE.counts}
        filterAgent="prn_vigil_bot"
      />,
    );

    // Header counts stay full-thread server counts
    expect(screen.getByText("5 filed · 1 dissent")).toBeTruthy();

    // Only VIGIL's dispatch is shown
    const articles = container.querySelectorAll("article.nightwire-dispatch");
    expect(articles).toHaveLength(1);
    expect(articles[0]?.getAttribute("data-agent")).toBe("VIGIL");
  });
});

describe("mentions.ts (AC 3 / D010)", () => {
  it("parses @risk, @macro, @quill, @ledger, @atlas and role/callsign aliases into unique principal_ids while ignoring emails and unknown mentions", () => {
    expect(extractMentionTokens("Ask @risk, @MACRO, and user@risk.example plus @risk.")).toEqual([
      "risk",
      "macro",
    ]);

    expect(
      parseAddressedMentions(
        "Check @risk @macro @quill @ledger @atlas on AAPL",
        SNAPSHOT_FIXTURE.participants,
      ),
    ).toEqual([
      "prn_vigil_bot",
      "prn_mara_bot",
      "prn_quill_bot",
      "prn_ledger_bot",
      "prn_atlas_bot",
    ]);

    expect(
      parseAddressedMentions(
        "@vigil @research @chief @unknown @owner",
        SNAPSHOT_FIXTURE.participants,
      ),
    ).toEqual(["prn_vigil_bot", "prn_quill_bot", "prn_atlas_bot"]);

    expect(
      resolveMentionedParticipants("@risk check cap", SNAPSHOT_FIXTURE.participants).map(
        (p) => p.callsign,
      ),
    ).toEqual(["VIGIL"]);

    // Object.prototype property names must never throw TypeError or match participants.
    expect(
      parseAddressedMentions(
        "@constructor @toString @hasOwnProperty @__proto__ check AAPL",
        SNAPSHOT_FIXTURE.participants,
      ),
    ).toEqual([]);
  });
});

describe("AskZone (AC 3 / R014 / D010)", () => {
  it("renders scenario chips with active amber fill, submits starter_id on click, and parses @mentions into addressed_principal_ids separately from display filtering", async () => {
    const submitted: AskZoneSubmitPayload[] = [];
    const onSubmit = vi.fn((payload: AskZoneSubmitPayload) => {
      submitted.push(payload);
      return true;
    });
    const onClearFilter = vi.fn();

    render(
      <AskZone
        starters={SNAPSHOT_FIXTURE.starters}
        activeStarterId="str_aapl_earnings"
        participants={SNAPSHOT_FIXTURE.participants}
        hasActiveFilter
        onClearFilter={onClearFilter}
        onSubmit={onSubmit}
      />,
    );

    // Active scenario chip has amber fill class & aria-pressed="true"
    const aaplChip = screen.getByRole("button", { name: "AAPL · earnings" });
    const driftChip = screen.getByRole("button", { name: "Portfolio drift" });
    expect(aaplChip.className).toContain("is-on");
    expect(aaplChip.getAttribute("aria-pressed")).toBe("true");
    expect(driftChip.getAttribute("aria-pressed")).toBe("false");

    // Clicking a scenario chip invokes submission with starter_id
    fireEvent.click(driftChip);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(submitted[0]).toEqual({
      prompt: "Where has the book drifted from the mandate?",
      starter_id: "str_portfolio_drift",
      addressed_principal_ids: [],
    });

    // Submitting a prompt with @risk and @macro populates addressed_principal_ids without touching display filter
    const input = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    fireEvent.change(input, {
      target: { value: "@risk and @macro: how exposed is AAPL?" },
    });
    fireEvent.click(screen.getByRole("button", { name: /File/i }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(2));
    expect(submitted[1]).toEqual({
      prompt: "@risk and @macro: how exposed is AAPL?",
      starter_id: null,
      addressed_principal_ids: ["prn_vigil_bot", "prn_mara_bot"],
    });
    expect(onClearFilter).not.toHaveBeenCalled();
    expect(input.value).toBe("");
  });

  it("focuses the ask input on `/` when not typing and clears active agent filter on `Escape` without wiping draft text", () => {
    const onSubmit = vi.fn();
    const onClearFilter = vi.fn();

    render(
      <div>
        <button type="button">Outside button</button>
        <input aria-label="Other field" type="text" />
        <AskZone
          starters={SNAPSHOT_FIXTURE.starters}
          participants={SNAPSHOT_FIXTURE.participants}
          hasActiveFilter
          onClearFilter={onClearFilter}
          onSubmit={onSubmit}
        />
      </div>,
    );

    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    const otherField = screen.getByRole("textbox", { name: "Other field" }) as HTMLInputElement;
    const outsideButton = screen.getByRole("button", { name: "Outside button" });

    // `/` does NOT steal focus while typing in another input
    otherField.focus();
    fireEvent.keyDown(otherField, { key: "/" });
    expect(document.activeElement).toBe(otherField);

    // `/` focuses the ask input when not typing
    outsideButton.focus();
    fireEvent.keyDown(outsideButton, { key: "/" });
    expect(document.activeElement).toBe(askInput);

    // Type draft text, then press Escape: clears active filter without wiping text
    fireEvent.change(askInput, { target: { value: "@quill read page 14" } });
    fireEvent.keyDown(askInput, { key: "Escape" });

    expect(onClearFilter).toHaveBeenCalledTimes(1);
    expect(askInput.value).toBe("@quill read page 14");
  });

  it("renders RFC 9457 Problem errors inline while preserving the pending draft", async () => {
    const validationProblem: Problem = {
      type: "https://terminalq.local/problems/validation-error",
      title: "Validation failed",
      status: 400,
      detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
      code: "validation_error",
      instance: "/api/v1/rooms/room_night_wire/submissions",
      errors: [
        {
          field: "prompt",
          code: "too_long",
          message: "prompt must be 4000 characters or fewer",
        },
      ],
    };

    const onSubmit = vi.fn(async () => false);
    const { rerender } = render(
      <AskZone
        starters={SNAPSHOT_FIXTURE.starters}
        participants={SNAPSHOT_FIXTURE.participants}
        onSubmit={onSubmit}
      />,
    );

    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;
    fireEvent.change(askInput, { target: { value: "Pending draft to preserve" } });
    fireEvent.submit(askInput.closest("form")!);

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));

    rerender(
      <AskZone
        starters={SNAPSHOT_FIXTURE.starters}
        participants={SNAPSHOT_FIXTURE.participants}
        onSubmit={onSubmit}
        error={validationProblem}
      />,
    );

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Validation failed");
    expect(alert.textContent).toContain("prompt: prompt must be 4000 characters or fewer");
    expect(askInput.getAttribute("aria-invalid")).toBe("true");
    expect(askInput.getAttribute("aria-describedby")).toBe(alert.id);
    expect(askInput.value).toBe("Pending draft to preserve");
  });

  it("ignores empty submissions, enforces the 4000-scalar-char contract limit while preserving draft, preserves in-flight edits, and handles @constructor safely", async () => {
    let resolvePending!: (accepted: boolean) => void;
    const onSubmit = vi.fn(
      (_payload: AskZoneSubmitPayload) =>
        new Promise<boolean>((resolve) => {
          resolvePending = resolve;
        }),
    );

    render(
      <AskZone
        starters={[]}
        participants={SNAPSHOT_FIXTURE.participants}
        mode="live"
        onSubmit={onSubmit}
      />,
    );

    expect(screen.getByText("live desk")).toBeTruthy();
    const askInput = screen.getByRole("textbox", { name: "Ask the desk" }) as HTMLInputElement;

    // Empty/whitespace submit is ignored without error
    fireEvent.change(askInput, { target: { value: "   " } });
    fireEvent.submit(askInput.closest("form")!);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).toBeNull();

    // Prompts over 500 chars and up to 4000 Unicode scalar values (including surrogate-pair emoji) are accepted
    const validLongDraft = "📈".repeat(4000);
    fireEvent.change(askInput, { target: { value: validLongDraft } });
    fireEvent.submit(askInput.closest("form")!);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("alert")).toBeNull();

    // Typing a new draft while the previous async submission is in flight must not be wiped when the prior submit resolves
    fireEvent.change(askInput, { target: { value: "@constructor follow-up while in flight" } });
    resolvePending(true);
    await waitFor(() => expect(askInput.value).toBe("@constructor follow-up while in flight"));

    // Submitting @constructor succeeds without throwing TypeError and resolves addressed_principal_ids to []
    fireEvent.submit(askInput.closest("form")!);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(2));
    expect(onSubmit.mock.calls[1]![0]).toEqual({
      prompt: "@constructor follow-up while in flight",
      starter_id: null,
      addressed_principal_ids: [],
    });
    resolvePending(true);
    await waitFor(() => expect(askInput.value).toBe(""));

    // Over-length prompt (>4000 scalar chars) shows inline validation error without calling onSubmit or wiping text
    const overLimitDraft = "A".repeat(4001);
    fireEvent.change(askInput, { target: { value: overLimitDraft } });
    fireEvent.submit(askInput.closest("form")!);
    expect(onSubmit).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("alert").textContent).toContain("4000 characters or fewer");
    expect(askInput.value).toBe(overLimitDraft);
  });
});
