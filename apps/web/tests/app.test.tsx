import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshot from "../../../contracts/examples/room-snapshot.json";
import { TerminalQApp, TerminalQAppView } from "../src/TerminalQApp";
import { useLastRoom } from "../src/hooks/useLastRoom";

vi.mock("../src/hooks/useLastRoom", () => ({
  useLastRoom: vi.fn(),
}));

const useLastRoomMock = vi.mocked(useLastRoom);

afterEach(() => {
  cleanup();
  useLastRoomMock.mockReset();
});

describe("TerminalQApp", () => {
  it("renders the presentational room view from typed fixture-backed state", () => {
    render(
      <TerminalQAppView
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot,
          notice: null,
        }}
      />,
    );

    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
    expect(useLastRoomMock).not.toHaveBeenCalled();
  });

  it("renders the restored room, briefing, evidence and stable identifiers", () => {
    useLastRoomMock.mockReturnValue({
      status: "ready",
      roomId: "room_night_wire",
      snapshot,
      notice: null,
    });

    render(<TerminalQApp productName="TerminalQ" />);

    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
    expect(
      screen.getByText(
        "Synthetic evidence supports a measured watch posture while concentration remains within the demonstration mandate.",
      ),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Provenance" }));
    expect(screen.getByText("evd_filing_001")).toBeTruthy();
    expect(
      screen.getByText(
        "Deterministic fixture excerpt showing stable synthetic revenue and margins.",
      ),
    ).toBeTruthy();
  });

  it("ignores a superseded briefing that appears before the current briefing", () => {
    const staleBriefing = {
      ...snapshot.artifacts[0],
      artifact_id: "brief_stale_001",
      status: "superseded",
      lede: "Stale briefing must not be restored.",
      evidence_ids: ["evd_stale_001"],
    };
    const unrelatedEvidence = {
      ...snapshot.evidence[0],
      evidence_id: "evd_stale_001",
      excerpt: "Evidence linked only to the superseded briefing.",
    };
    useLastRoomMock.mockReturnValue({
      status: "ready",
      roomId: "room_night_wire",
      snapshot: {
        ...snapshot,
        artifacts: [staleBriefing, ...snapshot.artifacts],
        evidence: [unrelatedEvidence, ...snapshot.evidence],
      },
      notice: null,
    });

    render(<TerminalQApp productName="TerminalQ" />);

    expect(screen.getByText("brief_0001")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Provenance" }));
    expect(screen.getByText("evd_filing_001")).toBeTruthy();
    expect(screen.queryByText("brief_stale_001")).toBeNull();
    expect(screen.queryByText("Stale briefing must not be restored.")).toBeNull();
    expect(screen.queryByText("evd_stale_001")).toBeNull();
    expect(screen.queryByText("Evidence linked only to the superseded briefing.")).toBeNull();
  });

  it.each([
    ["unavailable", "The saved room is no longer available."],
    ["unauthorized", "Sign in to reopen your saved room."],
    ["error", "The saved room could not be restored."],
  ] as const)("renders a safe %s state without protected content", (status, notice) => {
    useLastRoomMock.mockReturnValue({
      status,
      roomId: null,
      snapshot: null,
      notice,
    });

    render(<TerminalQApp productName="TerminalQ" />);

    expect(screen.getByText(notice)).toBeTruthy();
    expect(screen.queryByText("brief_0001")).toBeNull();
    expect(screen.queryByText("evd_filing_001")).toBeNull();
  });
});
