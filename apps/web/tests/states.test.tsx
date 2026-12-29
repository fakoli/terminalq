import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import snapshot from "../../../contracts/examples/room-snapshot.json";
import { ErrorState, PanelErrorState } from "../src/components/ErrorState";
import { LoadingState } from "../src/components/LoadingState";
import { NightWireShell } from "../src/components/NightWireShell";

afterEach(() => {
  cleanup();
});

describe("Recovery and loading states (T129)", () => {
  it("renders accessible loading placeholders across wire, convening, roster, and panel variants", () => {
    const { rerender } = render(<LoadingState variant="wire" />);

    expect(document.querySelector('[data-state="loading"][data-loading-variant="wire"]')).not.toBeNull();
    expect(screen.getByText("Restoring your saved room…")).toBeTruthy();
    expect(screen.getByText("Loading brief…")).toBeTruthy();
    expect(screen.getByText("Specialist replies")).toBeTruthy();

    rerender(
      <LoadingState
        variant="convening"
        eyebrow="Loading brief…"
        detail="gathering dispatches"
        label="Convening briefing"
      />,
    );
    const convening = screen.getByRole("region", { name: "Convening briefing" });
    expect(convening.getAttribute("aria-busy")).toBe("true");
    expect(convening.getAttribute("data-loading-variant")).toBe("convening");
    expect(convening.textContent).toContain("gathering dispatches");

    rerender(<LoadingState variant="roster" />);
    expect(screen.getByText("Loading desk roster…")).toBeTruthy();
    expect(document.querySelectorAll(".nw-skeleton-row").length).toBe(3);

    rerender(<LoadingState variant="panel" panelName="Portfolio" barWidth="80" />);
    expect(screen.getByText("Loading Portfolio…")).toBeTruthy();
    expect(document.querySelectorAll(".nw-skeleton-bar.nw-skeleton-w-80").length).toBe(3);
  });

  it("distinguishes empty, interrupted, unavailable, unauthorized, and partial ErrorState variants with recovery actions (AC 1)", () => {
    const onRetry = vi.fn();
    const onSecondary = vi.fn();

    const { rerender } = render(<ErrorState kind="empty" onRetry={onRetry} />);
    let card = document.querySelector('[data-state="empty"]');
    expect(card).not.toBeNull();
    expect(card?.classList.contains("nw-state-card-amber")).toBe(true);
    expect(screen.getByRole("heading", { name: "No saved room is selected." })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(
      <ErrorState
        kind="interrupted"
        detail="The room stream disconnected before the briefing completed."
        guidance="Retry to restore the latest persisted revision."
        onRetry={onRetry}
      />,
    );
    card = document.querySelector('[data-state="interrupted"]');
    expect(card).not.toBeNull();
    expect(card?.classList.contains("nw-state-card-error")).toBe(true);
    expect(screen.getByRole("heading", { name: "Could not restore saved room" })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe(
      "The room stream disconnected before the briefing completed.",
    );
    expect(screen.getByText("Retry to restore the latest persisted revision.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry restore" }));
    expect(onRetry).toHaveBeenCalledTimes(2);

    rerender(
      <ErrorState
        kind="unavailable"
        detail="The saved room was archived or removed."
        onRetry={onRetry}
        secondaryActionLabel="Return to desk"
        onSecondaryAction={onSecondary}
      />,
    );
    card = document.querySelector('[data-state="unavailable"]');
    expect(card).not.toBeNull();
    expect(screen.getByRole("heading", { name: "Saved room unavailable" })).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("The saved room was archived or removed.");
    fireEvent.click(screen.getByRole("button", { name: "Return to desk" }));
    expect(onSecondary).toHaveBeenCalledTimes(1);

    rerender(
      <ErrorState
        kind="unauthorized"
        detail="Sign in to reopen your saved room."
        onRetry={onRetry}
        retrying
      />,
    );
    card = document.querySelector('[data-state="unauthorized"]');
    expect(card?.getAttribute("aria-busy")).toBe("true");
    expect(screen.getByRole("heading", { name: "Session authorization required" })).toBeTruthy();
    const retryingButton = screen.getByRole("button", { name: "Retrying…" });
    expect(retryingButton.hasAttribute("disabled")).toBe(true);

    rerender(<ErrorState kind="partial" onRetry={onRetry} />);
    card = document.querySelector('[data-state="partial"]');
    expect(card).not.toBeNull();
    expect(card?.classList.contains("nw-state-card-amber")).toBe(true);
    expect(screen.getByRole("heading", { name: "Some optional panels could not be loaded" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry failed panels" }));
    expect(onRetry).toHaveBeenCalledTimes(3);
  });

  it("renders a standalone PanelErrorState with a panel-specific accessible retry button", () => {
    const onRetry = vi.fn();
    const { rerender } = render(
      <PanelErrorState
        panelName="Portfolio"
        title="Book unavailable"
        detail="Portfolio snapshot timed out."
        onRetry={onRetry}
      />,
    );

    const region = screen.getByRole("region", { name: "Portfolio error" });
    expect(region.getAttribute("data-panel-state")).toBe("error");
    expect(region.getAttribute("data-panel-name")).toBe("Portfolio");
    expect(within(region).getByText("Panel unavailable")).toBeTruthy();
    expect(within(region).getByText("Book unavailable")).toBeTruthy();
    expect(within(region).getByRole("status").textContent).toBe("Portfolio snapshot timed out.");

    fireEvent.click(within(region).getByRole("button", { name: "Retry Portfolio" }));
    expect(onRetry).toHaveBeenCalledTimes(1);

    rerender(
      <PanelErrorState
        panelName="Portfolio"
        title="Book unavailable"
        detail="Portfolio snapshot timed out."
        onRetry={onRetry}
        retrying
      />,
    );
    const busyRegion = screen.getByRole("region", { name: "Portfolio error" });
    expect(busyRegion.getAttribute("aria-busy")).toBe("true");
    expect(
      within(busyRegion).getByRole("button", { name: "Retrying Portfolio…" }).hasAttribute("disabled"),
    ).toBe(true);
  });

  it("keeps the working wire visible and exposes a panel-specific retry when an optional panel fails (AC 2)", () => {
    const onRetryRoom = vi.fn();
    const onRetryPanel = vi.fn();

    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot,
          notice: null,
        }}
        panelErrors={{
          book: {
            title: "Book unavailable",
            detail: "Portfolio snapshot timed out.",
          },
        }}
        onRetry={onRetryRoom}
        onRetryPanel={onRetryPanel}
      />,
    );

    const wire = screen.getByRole("main", { name: "The wire" });
    expect(wire.getAttribute("data-room-state")).toBe("partial");

    // Working wire remains completely visible and interactive
    expect(screen.getByRole("heading", { name: "Night Wire" })).toBeTruthy();
    expect(screen.getByText("brief_0001")).toBeTruthy();
    expect(screen.getByText("Measured watch posture")).toBeTruthy();
    expect(screen.getByText("Synthetic filing pulse")).toBeTruthy();
    expect(document.querySelector('[data-evidence-id="evd_filing_001"]')).toBeTruthy();
    expect(screen.getByLabelText("Ask the desk").hasAttribute("disabled")).toBe(false);

    // Non-blocking partial room notice is visible
    const partialNotice = screen.getByRole("status", { name: "Partial room notice" });
    expect(partialNotice.getAttribute("data-state")).toBe("partial");
    expect(partialNotice.textContent).toContain("Portfolio");
    expect(partialNotice.textContent).toContain("The wire remains visible.");

    // Sibling optional panels remain populated
    const mandatePanel = screen.getByRole("heading", { name: "Mandate" }).closest("section");
    const bookPanel = screen.getByRole("heading", { name: "Portfolio" }).closest("section");
    const ledgerPanel = screen.getByRole("heading", { name: "Ledger" }).closest("section");

    expect(mandatePanel?.getAttribute("data-panel-state")).toBe("ready");
    expect(bookPanel?.getAttribute("data-panel-state")).toBe("error");
    expect(ledgerPanel?.getAttribute("data-panel-state")).toBe("ready");

    // Panel-specific error and retry inside Portfolio without replacing the room
    expect(within(bookPanel!).getByText("Book unavailable")).toBeTruthy();
    expect(within(bookPanel!).getByText("Portfolio snapshot timed out.")).toBeTruthy();
    fireEvent.click(within(bookPanel!).getByRole("button", { name: "Retry Portfolio" }));

    expect(onRetryPanel).toHaveBeenCalledTimes(1);
    expect(onRetryPanel).toHaveBeenCalledWith("book");
    expect(onRetryRoom).not.toHaveBeenCalled();
  });

  it("supports independent retries across multiple failed optional panels without hiding working panels", () => {
    const onRetryPanel = vi.fn();

    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot,
          notice: null,
        }}
        panelErrors={{
          mandate: {
            detail: "Mandate service returned 503.",
            retrying: true,
          },
          ledger: {
            title: "Ledger unavailable",
            detail: "Ledger projection is temporarily unavailable.",
          },
        }}
        onRetryPanel={onRetryPanel}
      />,
    );

    // Portfolio stays populated while Mandate and Ledger show panel-scoped errors
    const bookPanel = screen.getByRole("heading", { name: "Portfolio" }).closest("section");
    expect(bookPanel?.getAttribute("data-panel-state")).toBe("ready");

    // Mandate retry is disabled while retrying, Ledger retry stays clickable
    expect(screen.getByRole("button", { name: "Retrying Mandate…" }).hasAttribute("disabled")).toBe(
      true,
    );
    const ledgerRetry = screen.getByRole("button", { name: "Retry Ledger" });
    expect(ledgerRetry.hasAttribute("disabled")).toBe(false);
    fireEvent.click(ledgerRetry);
    expect(onRetryPanel).toHaveBeenCalledWith("ledger");
  });

  it("distinguishes empty, populated, interrupted, unavailable, and partially loaded room states in NightWireShell (AC 1)", () => {
    const onRetry = vi.fn();
    const onRetryPanel = vi.fn();

    const { rerender } = render(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "empty", roomId: null, snapshot: null, notice: null }}
        panelErrors={{ book: { detail: "Should not leak into empty state." } }}
        onRetry={onRetry}
      />,
    );

    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-room-state")).toBe(
      "empty",
    );
    expect(screen.getByRole("heading", { name: "No saved room is selected." })).toBeTruthy();
    expect(screen.queryByText("Should not leak into empty state.")).toBeNull();

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "ready", roomId: "room_night_wire", snapshot, notice: null }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-room-state")).toBe(
      "ready",
    );
    expect(screen.getByText("brief_0001")).toBeTruthy();
    expect(screen.queryByRole("status", { name: "Partial room notice" })).toBeNull();

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "ready", roomId: "room_night_wire", snapshot, notice: null }}
        panelErrors={{ ledger: { detail: "Ledger query failed." } }}
        onRetryPanel={onRetryPanel}
      />,
    );
    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-room-state")).toBe(
      "partial",
    );
    fireEvent.click(screen.getByRole("button", { name: "Retry failed panels" }));
    expect(onRetryPanel).toHaveBeenCalledWith("ledger");

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "error",
          roomId: null,
          snapshot: null,
          notice: "Connection interrupted during room restore.",
        }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-room-state")).toBe(
      "error",
    );
    expect(screen.getByRole("heading", { name: "Could not restore saved room" })).toBeTruthy();

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "unavailable",
          roomId: null,
          snapshot: null,
          notice: "The saved room is no longer available.",
        }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByRole("main", { name: "The wire" }).getAttribute("data-room-state")).toBe(
      "unavailable",
    );
    expect(screen.getByRole("heading", { name: "Saved room unavailable" })).toBeTruthy();
  });
});
