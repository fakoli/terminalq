import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshot from "../../../contracts/examples/room-snapshot.json";
import { TerminalQApp } from "../src/TerminalQApp";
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
  it("renders the restored room, briefing, evidence and stable identifiers", () => {
    useLastRoomMock.mockReturnValue({
      status: "ready",
      roomId: "room_night_wire",
      snapshot,
      notice: null,
    });

    render(<TerminalQApp />);

    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
    expect(
      screen.getByText(
        "Synthetic evidence supports a measured watch posture while concentration remains within the demonstration mandate.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("evd_filing_001")).toBeTruthy();
    expect(
      screen.getByText(
        "Deterministic fixture excerpt showing stable synthetic revenue and margins.",
      ),
    ).toBeTruthy();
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

    render(<TerminalQApp />);

    expect(screen.getByText(notice)).toBeTruthy();
    expect(screen.queryByText("brief_0001")).toBeNull();
    expect(screen.queryByText("evd_filing_001")).toBeNull();
  });
});
