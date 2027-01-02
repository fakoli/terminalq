import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createCompiledBriefsClient,
  type CompiledBrief,
  type CompiledBriefsApiClient,
} from "../src/api/compiledBriefs";
import {
  CompiledBriefView,
  type CompiledBriefViewArtifact,
} from "../src/components/CompiledBriefView";
import { useCompiledBrief } from "../src/hooks/useCompiledBrief";

afterEach(() => {
  cleanup();
});

function makeBrief(overrides: Partial<CompiledBrief> = {}): CompiledBrief {
  return {
    brief_id: "brief_cmp_0001",
    room_id: "room_night_wire",
    version: 1,
    supersedes_brief_id: null,
    title: "NVDA Quarterly Research Brief",
    subject_tickers: ["NVDA"],
    compiled_by_principal_id: "prn_owner_human",
    room_visibility: "shared",
    redaction_mode: "owner_private_excluded",
    verdict:
      "Hold core exposure pending gross-margin confirmation on next 10-Q; maintain discipline on position sizing.",
    stance_label: "HOLD",
    bull_case: [
      "Data-center compute demand remains supply-constrained across hyperscale capex guides.",
    ],
    dissent_bear_case: [
      "VIGIL: Customer concentration among top four cloud buyers raises downside elasticity.",
    ],
    key_numbers: [
      {
        metric: "Trailing revenue growth (YoY)",
        value_display: "+94.0%",
        as_of: "2026-10-27",
        source_label: "SEC EDGAR 10-Q",
        citation_id: "sec_edgar:nvda:10q:2026q3",
      },
    ],
    cited_sources: [
      {
        citation_id: "sec_edgar:nvda:10q:2026q3",
        title: "NVIDIA Corp. Form 10-Q (Q3)",
        source_label: "SEC EDGAR",
        provider_id: "sec_edgar",
        locator: "Item 2 MD&A",
        source_url: "https://example.test/sec/edgar/nvda-10q-2026q3",
        license_class: "open_government",
        redistribution_allowed: true,
        observed_at: "2026-12-31T22:00:00Z",
      },
    ],
    open_risks: [
      "Export-control revisions could constrain regional accelerator shipments.",
    ],
    disclaimers: [
      "Compiled strictly from room-visible evidence; unapproved owner-private holdings and documents are excluded.",
      "Informational research artifact only; not personalized investment advice or trade execution.",
    ],
    source_watermark_seq: 42,
    markdown_url: "/api/v1/rooms/room_night_wire/briefs/brief_cmp_0001/markdown",
    compiled_at: "2026-12-31T22:10:00Z",
    ...overrides,
  };
}

function Harness({
  client,
  onPrint,
}: {
  readonly client: CompiledBriefsApiClient;
  readonly onPrint: () => void;
}) {
  const controller = useCompiledBrief({
    roomId: "room_night_wire",
    canCompile: true,
    enabled: true,
    client,
    onPrint,
  });
  return <CompiledBriefView {...controller.viewProps} />;
}

describe("CompiledBriefView & broadsheet print stylesheet", () => {
  it("renders all structured sections, redaction badge, dissent, key numbers, citations, and triggers print", () => {
    const brief = makeBrief() as CompiledBriefViewArtifact;
    const onCompile = vi.fn();
    const onDownloadMarkdown = vi.fn();
    const onPrint = vi.fn();

    render(
      <CompiledBriefView
        briefs={[brief]}
        selectedBriefId={brief.brief_id}
        loading={false}
        compiling={false}
        downloading={false}
        canCompile={true}
        error={null}
        onCompile={onCompile}
        onDownloadMarkdown={onDownloadMarkdown}
        onPrint={onPrint}
      />,
    );

    expect(screen.getByText("NVDA Quarterly Research Brief")).toBeTruthy();
    expect(screen.getByText("Shared room — owner-private data excluded")).toBeTruthy();
    expect(screen.getByText("HOLD")).toBeTruthy();
    expect(
      screen.getByText(/VIGIL: Customer concentration among top four cloud buyers/),
    ).toBeTruthy();
    expect(screen.getByText("+94.0%")).toBeTruthy();
    expect(screen.getByText("NVIDIA Corp. Form 10-Q (Q3)")).toBeTruthy();
    expect(
      screen.getByText(/unapproved owner-private holdings and documents are excluded/),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Compile brief" }));
    expect(onCompile).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Export Markdown" }));
    expect(onDownloadMarkdown).toHaveBeenCalledWith(brief);

    fireEvent.click(screen.getByRole("button", { name: "Print / Export PDF" }));
    expect(onPrint).toHaveBeenCalledTimes(1);
  });

  it("loads briefs, compiles a new version, and triggers print through useCompiledBrief", async () => {
    const v1 = makeBrief();
    const v2 = makeBrief({
      brief_id: "brief_cmp_0002",
      version: 2,
      supersedes_brief_id: "brief_cmp_0001",
      title: "NVDA Updated Research Brief",
      markdown_url: "/api/v1/rooms/room_night_wire/briefs/brief_cmp_0002/markdown",
    });

    const client: CompiledBriefsApiClient = {
      list: vi.fn(async () => ({
        room_id: "room_night_wire",
        items: [v1],
        total: 1,
      })),
      compile: vi.fn(async () => v2),
      downloadMarkdown: vi.fn(async () => ({
        filename: "brief_cmp_0002-v2.md",
        markdown: "# NVDA Updated Research Brief\n",
      })),
    };
    const onPrint = vi.fn();

    render(<Harness client={client} onPrint={onPrint} />);

    await waitFor(() => {
      expect(screen.getByText("NVDA Quarterly Research Brief")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: "Compile brief" }));

    await waitFor(() => {
      expect(screen.getByText("NVDA Updated Research Brief")).toBeTruthy();
    });
    expect(screen.getByText(/Supersedes: brief_cmp_0001/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Print / Export PDF" }));
    expect(onPrint).toHaveBeenCalledTimes(1);
  });

  it("strictly validates API payloads and markdown download headers", async () => {
    const v1 = makeBrief();
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/markdown")) {
        return new Response("# NVDA Quarterly Research Brief\n", {
          status: 200,
          headers: {
            "content-type": "text/markdown",
            "content-disposition": 'attachment; filename="brief_cmp_0001-v1.md"',
            "cache-control": "no-store",
          },
        });
      }
      return new Response(
        JSON.stringify({ room_id: "room_night_wire", items: [v1], total: 1 }),
        {
          status: 200,
          headers: { "content-type": "application/json" },
        },
      );
    });

    const client = createCompiledBriefsClient(fetchMock as typeof fetch);
    const listed = await client.list("room_night_wire");
    expect(listed.total).toBe(1);
    expect(listed.items[0]?.brief_id).toBe("brief_cmp_0001");

    const exported = await client.downloadMarkdown("room_night_wire", "brief_cmp_0001");
    expect(exported.filename).toBe("brief_cmp_0001-v1.md");
    expect(exported.markdown).toContain("# NVDA Quarterly Research Brief");
  });

  it("ignores stale compileBrief responses after switching rooms", async () => {
    let resolveRoomA: ((brief: CompiledBrief) => void) | null = null;
    const roomABrief = makeBrief({
      brief_id: "brief_rooma_0001",
      room_id: "room_alpha",
      title: "Room Alpha Brief",
      markdown_url: "/api/v1/rooms/room_alpha/briefs/brief_rooma_0001/markdown",
    });

    const client: CompiledBriefsApiClient = {
      list: vi.fn(async (roomId: string) => ({
        room_id: roomId,
        items: [],
        total: 0,
      })),
      compile: vi.fn(
        () =>
          new Promise<CompiledBrief>((resolve) => {
            resolveRoomA = resolve;
          }),
      ),
      downloadMarkdown: vi.fn(async () => ({
        filename: "brief.md",
        markdown: "# Brief\n",
      })),
    };

    function RoomSwitchHarness({ roomId }: { readonly roomId: string }) {
      const controller = useCompiledBrief({
        roomId,
        canCompile: true,
        enabled: true,
        client,
      });
      return <CompiledBriefView {...controller.viewProps} />;
    }

    const { rerender } = render(<RoomSwitchHarness roomId="room_alpha" />);
    await waitFor(() => {
      expect(client.list).toHaveBeenCalledWith("room_alpha", expect.any(AbortSignal));
    });

    fireEvent.click(screen.getByRole("button", { name: "Compile brief" }));
    expect(client.compile).toHaveBeenCalledTimes(1);

    // Switch to Room Beta before Room Alpha's compile resolves.
    rerender(<RoomSwitchHarness roomId="room_beta" />);
    await waitFor(() => {
      expect(client.list).toHaveBeenCalledWith("room_beta", expect.any(AbortSignal));
    });

    resolveRoomA!(roomABrief);
    await new Promise((r) => setTimeout(r, 20));

    expect(screen.queryByText("Room Alpha Brief")).toBeNull();
  });

  it("defines @media print rules hiding masthead, nav chrome, transcript, composer, and rails while keeping sheet crisp", () => {
    const cssPath = resolve(process.cwd(), "src/nightwire/print.css");
    const css = readFileSync(cssPath, "utf8");
    expect(css).toContain("@media print");
    expect(css).toContain(".tq-rooms-masthead");
    expect(css).toContain(".tq-rooms-wire-scroll");
    expect(css).toContain(".tq-rooms-rail");
    expect(css).toContain(".tq-rooms-inspector");
    expect(css).toContain(".tq-rooms-composer");
    expect(css).toContain(".tq-compiled-brief-toolbar");
    expect(css).toContain(".tq-compiled-brief-dissent");
    expect(css).toContain(".tq-compiled-brief-table");
    expect(css).toContain("display: none !important");
    const printBlock = css.slice(css.indexOf("@media print {"));
    expect(printBlock).toContain(".tq-compiled-brief-dialog-host");
    expect(printBlock).toContain("display: block !important");
    expect(printBlock).not.toContain("display: flex");
    expect(printBlock).not.toContain("min(860px");
  });
});
