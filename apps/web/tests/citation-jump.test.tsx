import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MessageBody } from "../src/components/MessageBody";
import { RoomsWorkspaceLayout } from "../src/components/RoomsWorkspaceLayout";
import { parseDocumentCitationString, splitInlineCitations } from "../src/components/citationParser";
import type { ThreadContribution } from "../src/components/MessageThreadList";
import type {
  InspectorEvidenceItem,
  InspectorLedgerData,
} from "../src/components/RoomInspector";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const SAMPLE_EVIDENCE: readonly InspectorEvidenceItem[] = [
  {
    evidence_id: "ev_sec_10q_01",
    room_id: "room_cit",
    source_name: "SEC EDGAR",
    source_kind: "filing",
    title: "Q3 10-Q Revenue",
    locator: "10-Q Item 2",
    excerpt: "Data center revenue rose 18% sequentially.",
    observation_time: "2027-01-01T14:00:00Z",
    retrieved_at: "2027-01-02T12:00:00Z",
    license_class: "open_government",
    redistribution_allowed: true,
    attribution_text: "SEC EDGAR public filing",
  },
];

const SAMPLE_LEDGER: InspectorLedgerData = {
  artifact_id: "art_ledger_01",
  source_count: 2,
  conflict_count: 1,
  entries: [
    {
      entry_id: "led_01",
      tag: "Conflict",
      text: "Margin figure differs from consensus model by 40 bps.",
      status: "flag",
      evidence_ids: ["doc_q3memo#p14"],
    },
  ],
};

function makeContribution(body: string, id = "ctb_01"): ThreadContribution {
  return {
    contribution_id: id,
    room_id: "room_cit",
    order: 1,
    author: {
      principal_id: "prn_bot_1",
      kind: "bot",
      display_name: "Ledger",
      handle: "@ledger",
    },
    kind: "message",
    title: "Q3 Margin Check",
    summary: "",
    body,
    status: "filed",
    revision: 1,
    created_at: "2027-01-02T12:05:00Z",
    evidence_ids: [],
  };
}

describe("inline citation parser and jump to Inspector Sources (T1407)", () => {
  it("parses evidence IDs and doc locators cleanly while leaving code spans untouched", () => {
    expect(parseDocumentCitationString("doc_q3memo#p14")?.citationId).toBe("doc_q3memo#p14");
    expect(parseDocumentCitationString("doc_q3memo r.3")?.citationId).toBe("doc_q3memo#r3");
    const tokens = splitInlineCitations(
      "Compare [ev_sec_10q_01] with doc_q3memo p.14 and [doc_csv01#r3].",
    );
    const parsed = tokens.filter((t) => typeof t !== "string");
    expect(parsed.map((p) => p.raw)).toEqual([
      "ev_sec_10q_01",
      "doc_q3memo#p14",
      "doc_csv01#r3",
    ]);

    const onSelect = vi.fn();
    render(
      <MessageBody
        body={"See [doc_q3memo#p14], `doc_code#p99`, and [ref doc_link#p2](https://example.com)."}
        contributionId="ctb_test"
        onSelectCitation={onSelect}
      />,
    );
    const btn = screen.getByRole("button", { name: "Inspect source doc_q3memo p.14" });
    fireEvent.click(btn);
    expect(onSelect).toHaveBeenCalledWith("doc_q3memo#p14", "ctb_test");
    // Code span and Markdown link labels must never render interactive citation buttons.
    expect(screen.queryByRole("button", { name: /doc_code/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /doc_link/ })).toBeNull();
  });

  it("reports unavailable when server returns excerpts for a different page_or_row", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            document_id: "doc_q3memo",
            room_id: "room_cit",
            scope: "room_shared",
            filename: "q3-memo.pdf",
            extraction_status: "extracted",
            license_class: "user_supplied",
            excerpts: [
              {
                chunk_seq: 0,
                page_or_row: 1,
                locator_label: "p.1",
                section_title: null,
                char_start: 0,
                char_end: 20,
                text: "Unrelated page one text.",
                citation_id: "doc_q3memo#p1",
              },
            ],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        ),
      ),
    );

    render(
      <RoomsWorkspaceLayout
        viewportMode="intermediate"
        rooms={[
          {
            room_id: "room_cit",
            title: "Earnings Desk",
            role: "owner",
            room_kind: "persistent",
            room_status: "active",
            room_role: "owner",
            unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 0 },
          },
        ]}
        activeRoomId="room_cit"
        activeRoomTitle="Earnings Desk"
        activeRoomProfile="night_wire"
        onSelectRoom={() => {}}
        members={[
          {
            principal_id: "prn_owner",
            kind: "human",
            display_name: "Owner",
            room_role: "owner",
            status: "active",
          },
        ]}
        contributions={[makeContribution("Check [doc_q3memo#p14].")]}
        evidence={SAMPLE_EVIDENCE}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Inspect source doc_q3memo p.14" }));
    const card = await screen.findByTestId("inspector-cited-document");
    await waitFor(() =>
      expect(card.getAttribute("data-citation-status")).toBe("unavailable"),
    );
    expect(card.textContent).not.toContain("Unrelated page one text.");
  });

  it("expands collapsed Inspector to Sources, fetches document excerpt, shows license & conflict row, and moves focus", async () => {
    const fetchMock = vi.fn(async () =>
      new Response(
        JSON.stringify({
          document_id: "doc_q3memo",
          room_id: "room_cit",
          scope: "room_shared",
          filename: "q3-memo.pdf",
          extraction_status: "extracted",
          license_class: "user_supplied",
          excerpts: [
            {
              chunk_seq: 13,
              page_or_row: 14,
              locator_label: "p.14",
              section_title: null,
              char_start: 0,
              char_end: 52,
              text: "Gross margin guidance raised to 74.2% for Q4 FY2027.",
              citation_id: "doc_q3memo#p14",
            },
          ],
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      ),
    );
    vi.stubGlobal("fetch", fetchMock);

    render(
      <RoomsWorkspaceLayout
        viewportMode="intermediate"
        rooms={[
          {
            room_id: "room_cit",
            title: "Earnings Desk",
            role: "owner",
            room_kind: "persistent",
            room_status: "active",
            room_role: "owner",
            unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 0 },
          },
        ]}
        activeRoomId="room_cit"
        activeRoomTitle="Earnings Desk"
        activeRoomProfile="night_wire"
        onSelectRoom={() => {}}
        members={[
          {
            principal_id: "prn_owner",
            kind: "human",
            display_name: "Owner",
            room_role: "owner",
            status: "active",
          },
        ]}
        contributions={[makeContribution("Guidance moved per [doc_q3memo#p14].")]}
        evidence={SAMPLE_EVIDENCE}
        ledger={SAMPLE_LEDGER}
      />,
    );

    // Inspector starts collapsed.
    expect(screen.queryByTestId("inspector-cited-document")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Inspect source doc_q3memo p.14" }));

    const card = await screen.findByTestId("inspector-cited-document");
    await waitFor(() =>
      expect(card.getAttribute("data-citation-status")).toBe("ready"),
    );
    expect(card.textContent).toContain("q3-memo.pdf");
    expect(card.textContent).toContain("Gross margin guidance raised to 74.2%");
    expect(card.textContent).toContain("user_supplied");
    expect(screen.getByTestId("inspector-cited-conflict-row").textContent).toContain(
      "Margin figure differs from consensus model by 40 bps.",
    );
    expect(document.activeElement).toBe(card);
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/v1/rooms/room_cit/documents/doc_q3memo/excerpts?page_or_row=14",
      expect.objectContaining({ method: "GET", cache: "no-store" }),
    );
  });

  it("renders honest unavailable status when cited document returns 404 or evidence ID is missing", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            type: "about:blank",
            title: "Not Found",
            status: 404,
            detail: "Document not found.",
          }),
          { status: 404, headers: { "Content-Type": "application/problem+json" } },
        ),
      ),
    );

    render(
      <RoomsWorkspaceLayout
        viewportMode="intermediate"
        rooms={[
          {
            room_id: "room_cit",
            title: "Earnings Desk",
            role: "owner",
            room_kind: "persistent",
            room_status: "active",
            room_role: "owner",
            unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 0 },
          },
        ]}
        activeRoomId="room_cit"
        activeRoomTitle="Earnings Desk"
        activeRoomProfile="night_wire"
        onSelectRoom={() => {}}
        members={[
          {
            principal_id: "prn_owner",
            kind: "human",
            display_name: "Owner",
            room_role: "owner",
            status: "active",
          },
        ]}
        contributions={[
          makeContribution("Deleted ref [doc_gone#r3] and missing [ev_revoked_99]."),
        ]}
        evidence={SAMPLE_EVIDENCE}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Inspect source doc_gone r.3" }));
    const unavail = await screen.findByTestId("inspector-cited-document");
    await waitFor(() =>
      expect(unavail.getAttribute("data-citation-status")).toBe("unavailable"),
    );
    expect(unavail.getAttribute("role")).toBe("status");
    expect(unavail.textContent).toContain("deleted, revoked, or is not accessible");

    fireEvent.click(screen.getByRole("button", { name: "Inspect source ev_revoked_99" }));
    const missing = await screen.findByTestId("inspector-missing-evidence");
    expect(missing.getAttribute("role")).toBe("status");
    expect(missing.textContent).toContain("ev_revoked_99");
  });

  it("expands collapsed Inspector and focuses matching timestamped evidence card for [ev_...]", async () => {
    render(
      <RoomsWorkspaceLayout
        viewportMode="intermediate"
        rooms={[
          {
            room_id: "room_cit",
            title: "Earnings Desk",
            role: "owner",
            room_kind: "persistent",
            room_status: "active",
            room_role: "owner",
            unread_counts: { unread_replies: 0, unread_mentions: 0, unread_approvals: 0 },
          },
        ]}
        activeRoomId="room_cit"
        activeRoomTitle="Earnings Desk"
        activeRoomProfile="night_wire"
        onSelectRoom={() => {}}
        members={[
          {
            principal_id: "prn_owner",
            kind: "human",
            display_name: "Owner",
            room_role: "owner",
            status: "active",
          },
        ]}
        contributions={[makeContribution("Confirmed in [ev_sec_10q_01].")]}
        evidence={SAMPLE_EVIDENCE}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Inspect source ev_sec_10q_01" }));
    const evCard = await screen.findByText("Q3 10-Q Revenue");
    const li = evCard.closest("li");
    expect(li?.getAttribute("data-evidence-id")).toBe("ev_sec_10q_01");
    expect(li?.getAttribute("data-highlighted")).toBe("true");
    await waitFor(() => expect(document.activeElement).toBe(li));
  });
});
