import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import rawSnapshot from "../../../contracts/examples/room-snapshot.json";
import { Composer } from "../src/components/Composer";
import { DispatchCard } from "../src/components/DispatchCard";
import type { DispatchContribution } from "../src/components/DispatchCard";
import { NightWireShell } from "../src/components/NightWireShell";
import type { NightWireRoomSnapshot } from "../src/components/NightWireShell";
import { Roster } from "../src/components/Roster";
import type { RosterParticipant } from "../src/components/Roster";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const baseSnapshot = rawSnapshot as unknown as NightWireRoomSnapshot;

function cloneSnapshot(overrides?: Partial<NightWireRoomSnapshot>): NightWireRoomSnapshot {
  return {
    ...structuredClone(baseSnapshot),
    ...overrides,
  };
}

afterEach(() => {
  cleanup();
});

describe("Night Wire keyboard navigation, focus preservation, reduced motion and reflow (T118)", () => {
  it("moves focus to the main wire landmark when activating the skip link", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: cloneSnapshot(),
          notice: null,
        }}
      />,
    );

    const skipLink = screen.getByRole("link", { name: "Skip to the wire" });
    const main = screen.getByRole("main", { name: "The wire" });
    expect(skipLink.getAttribute("href")).toBe("#night-wire-main");
    expect(main.getAttribute("tabindex")).toBe("-1");

    fireEvent.click(skipLink);
    expect(document.activeElement).toBe(main);
  });

  it("supports vertical, horizontal, Home, and End keyboard navigation across Roster buttons", () => {
    const onSelect = vi.fn();
    const participants: RosterParticipant[] = [
      {
        principal_id: "prn_owner",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        status: "active",
        joined_at: "2026-01-10T09:00:00Z",
      },
      {
        principal_id: "prn_wire",
        kind: "bot",
        display_name: "Desk Wire",
        handle: "@wire",
        role: "bot",
        specialty: "filings",
        status: "active",
        joined_at: "2026-01-10T09:01:00Z",
      },
      {
        principal_id: "prn_risk",
        kind: "bot",
        display_name: "Risk Desk",
        handle: "@risk",
        role: "bot",
        specialty: "mandate",
        status: "invited",
        joined_at: "2026-01-10T09:02:00Z",
      },
    ];

    render(
      <Roster
        participants={participants}
        counts={{ participants: 3, contributions: 3 }}
        selectedPrincipalId={null}
        onSelectPrincipal={onSelect}
        roomId="room_night_wire"
        watermarkSeq={5}
      />,
    );

    const allButton = screen.getByRole("button", { name: /ALL DISPATCHES/i });
    const ownerButton = screen.getByRole("button", { name: /Demo Owner/i });
    const wireButton = screen.getByRole("button", { name: /Desk Wire/i });
    const riskButton = screen.getByRole("button", { name: /Risk Desk/i });

    allButton.focus();
    fireEvent.keyDown(allButton, { key: "ArrowRight" });
    expect(document.activeElement).toBe(ownerButton);

    fireEvent.keyDown(ownerButton, { key: "ArrowDown" });
    expect(document.activeElement).toBe(wireButton);

    fireEvent.keyDown(wireButton, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(ownerButton);

    fireEvent.keyDown(ownerButton, { key: "End" });
    expect(document.activeElement).toBe(riskButton);

    fireEvent.keyDown(riskButton, { key: "Home" });
    expect(document.activeElement).toBe(allButton);

    fireEvent.keyDown(allButton, { key: "ArrowUp" });
    expect(document.activeElement).toBe(riskButton);

    expect(onSelect).not.toHaveBeenCalled();
  });

  it("announces participant filter activation and reset while preserving focus on Escape and '/' shortcuts", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: cloneSnapshot(),
          notice: null,
        }}
      />,
    );

    const liveRegion = document.querySelector('main#night-wire-main [aria-live="polite"]');
    expect(liveRegion?.getAttribute("aria-atomic")).toBe("true");
    expect(liveRegion?.textContent).toBe("");

    const riskButton = screen.getByRole("button", { name: /Risk Desk/i });
    riskButton.focus();
    fireEvent.click(riskButton);

    expect(riskButton.getAttribute("aria-pressed")).toBe("true");
    expect(liveRegion?.textContent).toBe("Showing contributions from Risk Desk.");
    expect(document.activeElement).toBe(riskButton);

    fireEvent.keyDown(riskButton, { key: "Escape" });
    expect(riskButton.getAttribute("aria-pressed")).toBe("false");
    expect(liveRegion?.textContent).toBe("Showing contributions from all participants.");
    expect(document.activeElement).toBe(riskButton);

    // '/' focuses the Composer input even when triggered from document.body or inside shell
    riskButton.blur();
    fireEvent.keyDown(document.body, { key: "/" });
    const askInput = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    expect(document.activeElement).toBe(askInput);
    expect(askInput.getAttribute("aria-describedby")).toBe("night-wire-ask-hint");
    expect(askInput.getAttribute("aria-keyshortcuts")).toBe("/");
  });

  it("links expanded DispatchCard provenance via aria-controls and collapses on Escape without clearing roster filter", () => {
    const snapshot = cloneSnapshot();
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot,
          notice: null,
        }}
      />,
    );

    // Activate participant filter for Desk Wire so ctb_0002 (which cites evd_filing_001) remains visible
    const wireButton = screen.getByRole("button", { name: /Desk Wire/i });
    fireEvent.click(wireButton);
    expect(wireButton.getAttribute("aria-pressed")).toBe("true");

    const sourceChip = screen.getByRole("button", { name: "Source · Synthetic filing index" });
    expect(sourceChip.getAttribute("aria-expanded")).toBe("false");
    expect(sourceChip.getAttribute("aria-controls")).toBeNull();

    sourceChip.focus();
    fireEvent.click(sourceChip);

    expect(sourceChip.getAttribute("aria-expanded")).toBe("true");
    const controlsId = sourceChip.getAttribute("aria-controls");
    expect(controlsId).toBeTruthy();
    const provenanceRegion = document.getElementById(controlsId!);
    expect(provenanceRegion).not.toBeNull();
    expect(provenanceRegion?.getAttribute("role")).toBe("region");

    // First Escape collapses the expanded provenance and keeps focus on the chip; roster filter stays active
    fireEvent.keyDown(sourceChip, { key: "Escape" });
    expect(sourceChip.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(sourceChip);
    expect(wireButton.getAttribute("aria-pressed")).toBe("true");

    // Second Escape clears the active roster filter while preserving focus on the chip
    fireEvent.keyDown(sourceChip, { key: "Escape" });
    expect(wireButton.getAttribute("aria-pressed")).toBe("false");
    expect(document.activeElement).toBe(sourceChip);
  });

  it("preserves focus on Roster, DispatchCard source chips, and Composer draft across live snapshot updates", () => {
    const initial = cloneSnapshot();
    const { rerender } = render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: initial,
          notice: null,
        }}
      />,
    );

    // 1. Focus on Roster button survives live snapshot revision + new contribution update
    const wireButton = screen.getByRole("button", { name: /Desk Wire/i });
    wireButton.focus();
    expect(document.activeElement).toBe(wireButton);

    const updatedRev = cloneSnapshot({
      revision: initial.revision + 1,
      watermark: { event_seq: initial.watermark.event_seq + 1, captured_at: "2026-01-15T14:35:00Z" },
      contributions: [
        ...initial.contributions,
        {
          contribution_id: "ctb_live_0004",
          room_id: "room_night_wire",
          order: 4,
          author: {
            principal_id: "prn_risk_bot",
            kind: "bot",
            display_name: "Risk Desk",
            handle: "@risk",
          },
          kind: "dispatch",
          title: "Live update dispatch",
          summary: "Live summary",
          body: "Fresh live update arrived while user navigates the desk.",
          status: "filed",
          stance: "neutral",
          revision: 1,
          created_at: "2026-01-15T14:35:00Z",
          evidence_ids: ["evd_filing_001"],
        },
      ],
    });

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: updatedRev,
          notice: null,
        }}
      />,
    );
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /Desk Wire/i }));
    expect(screen.getByText("Live update dispatch")).toBeTruthy();

    // 2. Focus on expanded DispatchCard source chip survives live snapshot update
    const chips = screen.getAllByRole("button", { name: "Source · Synthetic filing index" });
    const firstChip = chips[0]!;
    firstChip.focus();
    fireEvent.click(firstChip);
    expect(firstChip.getAttribute("aria-expanded")).toBe("true");

    const updatedRev2 = cloneSnapshot({
      ...updatedRev,
      revision: updatedRev.revision + 1,
      watermark: { event_seq: updatedRev.watermark.event_seq + 1, captured_at: "2026-01-15T14:36:00Z" },
    });

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: updatedRev2,
          notice: null,
        }}
      />,
    );
    expect(document.activeElement).toBe(firstChip);
    expect(firstChip.getAttribute("aria-expanded")).toBe("true");

    // 3. Focus and typed draft in Composer survive live snapshot updates
    const askInput = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    askInput.focus();
    fireEvent.change(askInput, { target: { value: "@risk check cap headroom" } });
    expect(askInput.value).toBe("@risk check cap headroom");

    const updatedRev3 = cloneSnapshot({
      ...updatedRev2,
      revision: updatedRev2.revision + 1,
      watermark: { event_seq: updatedRev2.watermark.event_seq + 1, captured_at: "2026-01-15T14:37:00Z" },
    });

    rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: updatedRev3,
          notice: null,
        }}
      />,
    );
    expect(document.activeElement).toBe(askInput);
    expect(askInput.value).toBe("@risk check cap headroom");
  });

  it("restores focus gracefully instead of dropping to body when a live update removes the focused participant, source chip, or dispatch card", () => {
    // A. Focused Roster participant removed on live update -> focus moves to sibling or ALL
    const participants: RosterParticipant[] = [
      {
        principal_id: "prn_a",
        kind: "bot",
        display_name: "Alpha Desk",
        role: "bot",
        status: "active",
        joined_at: "2026-01-10T09:00:00Z",
      },
      {
        principal_id: "prn_b",
        kind: "bot",
        display_name: "Beta Desk",
        role: "bot",
        status: "active",
        joined_at: "2026-01-10T09:01:00Z",
      },
    ];
    const rosterRender = render(
      <Roster
        participants={participants}
        counts={{ participants: 2, contributions: 2 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    const alphaBtn = screen.getByRole("button", { name: /Alpha Desk/i });
    alphaBtn.focus();
    expect(document.activeElement).toBe(alphaBtn);

    rosterRender.rerender(
      <Roster
        participants={[participants[1]!]}
        counts={{ participants: 1, contributions: 2 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /Beta Desk/i }));
    rosterRender.unmount();

    // B. Focused DispatchCard source chip removed on live update -> focus moves to remaining chip
    const contribution: DispatchContribution = {
      contribution_id: "ctb_focus_01",
      room_id: "room_night_wire",
      order: 1,
      author: {
        principal_id: "prn_wire",
        kind: "bot",
        display_name: "Desk Wire",
      },
      kind: "dispatch",
      title: "Focus chip update",
      summary: "Summary",
      body: "Body text.",
      status: "filed",
      revision: 1,
      created_at: "2026-01-15T14:30:00Z",
      evidence_ids: ["evd_1", "evd_2"],
    };
    const cardRender = render(<DispatchCard contribution={contribution} evidenceItems={[]} />);
    const chip1 = screen.getByRole("button", { name: "Missing source · evd_1" });
    chip1.focus();
    expect(document.activeElement).toBe(chip1);

    cardRender.rerender(
      <DispatchCard
        contribution={{ ...contribution, evidence_ids: ["evd_2"] }}
        evidenceItems={[]}
      />,
    );
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "Missing source · evd_2" }),
    );
    cardRender.unmount();

    // C. Focused contribution card removed from NightWireShell on live update -> focus moves to sibling card
    const snap = cloneSnapshot();
    const shellRender = render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: snap,
          notice: null,
        }}
      />,
    );
    const ctb2 = document.querySelector<HTMLElement>('[data-contribution-id="ctb_0002"]');
    expect(ctb2).not.toBeNull();
    const targetChip = within(ctb2!).getByRole("button", {
      name: "Source · Synthetic filing index",
    });
    targetChip.focus();
    expect(document.activeElement).toBe(targetChip);

    const withoutCtb2 = cloneSnapshot({
      revision: snap.revision + 1,
      contributions: snap.contributions.filter(
        (item) => (item as { contribution_id?: string }).contribution_id !== "ctb_0002",
      ),
    });
    shellRender.rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: withoutCtb2,
          notice: null,
        }}
      />,
    );
    expect(document.activeElement).not.toBe(document.body);
    expect(document.activeElement?.getAttribute("data-contribution-id")).toBe("ctb_0003");
  });

  it("submits drafts via Composer while preserving focus, named form landmark, and scoped shortcut description", () => {
    const onSubmitDraft = vi.fn();
    const { rerender } = render(
      <Composer
        disabled={false}
        statusLabel="synthetic demo"
        roomId="room_night_wire"
        onSubmitDraft={onSubmitDraft}
      />,
    );

    const form = screen.getByRole("form", { name: "Desk composer" });
    expect(form).toBeTruthy();
    const input = screen.getByLabelText("Ask the desk") as HTMLInputElement;
    const submit = screen.getByRole("button", { name: "Send" });
    expect(submit).toBeTruthy();

    const hintId = input.getAttribute("aria-describedby");
    expect(hintId).toBe("night-wire-ask-hint");
    const hintNode = document.getElementById(hintId!);
    expect(hintNode?.textContent).toContain("Enter to send, / to focus, Esc to clear filter");
    expect(hintNode?.textContent).not.toContain("synthetic demo");

    input.focus();
    fireEvent.change(input, { target: { value: "Check sector weights" } });
    fireEvent.submit(form);

    expect(onSubmitDraft).toHaveBeenCalledWith("Check sector weights");
    expect(input.value).toBe("");
    expect(document.activeElement).toBe(input);

    rerender(<Composer disabled statusLabel="loading" roomId="room_night_wire" onSubmitDraft={onSubmitDraft} />);
    expect(submit.getAttribute("aria-disabled")).toBe("true");
  });

  it("does not hijack focus on room switch, non-ready transitions, or after voluntary blur to whitespace (F2-F5, F10)", () => {
    // 1. Room switch from room_night_wire to room_other must not steal focus to a card in room_other
    const snapA = cloneSnapshot();
    const snapB = cloneSnapshot({
      room: { ...snapA.room, room_id: "room_other", title: "Other Wire" },
      contributions: snapA.contributions.map((item, idx) => ({
        ...(item as Record<string, unknown>),
        room_id: "room_other",
        contribution_id: `ctb_other_${idx + 1}`,
      })),
    });

    const shellRender = render(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "ready", roomId: "room_night_wire", snapshot: snapA, notice: null }}
      />,
    );

    const ctb2 = document.querySelector<HTMLElement>('[data-contribution-id="ctb_0002"]');
    const chip = within(ctb2!).getByRole("button", { name: "Source · Synthetic filing index" });
    chip.focus();
    expect(document.activeElement).toBe(chip);

    shellRender.rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "ready", roomId: "room_other", snapshot: snapB, notice: null }}
      />,
    );
    expect(document.activeElement?.getAttribute("data-contribution-id")).not.toBe("ctb_other_2");

    // 2. Voluntary blur to whitespace in NightWireShell disarms focus restoration on later removal
    const otherCtb2 = document.querySelector<HTMLElement>('[data-contribution-id="ctb_other_2"]');
    const otherChip = within(otherCtb2!).getByRole("button", {
      name: "Source · Synthetic filing index",
    });
    otherChip.focus();
    otherChip.blur();
    expect(document.activeElement).toBe(document.body);

    const snapBWithout2 = cloneSnapshot({
      ...snapB,
      revision: snapB.revision + 1,
      contributions: snapB.contributions.filter(
        (item) => (item as { contribution_id?: string }).contribution_id !== "ctb_other_2",
      ),
    });
    shellRender.rerender(
      <NightWireShell
        productName="TerminalQ"
        state={{ status: "ready", roomId: "room_other", snapshot: snapBWithout2, notice: null }}
      />,
    );
    expect(document.activeElement).toBe(document.body);
    shellRender.unmount();

    // 3. Voluntary blur to whitespace in Roster disarms focus restoration and empty roster resets cleanly
    const participants: RosterParticipant[] = [
      {
        principal_id: "prn_a",
        kind: "bot",
        display_name: "Alpha Desk",
        role: "bot",
        status: "active",
        joined_at: "2026-01-10T09:00:00Z",
      },
      {
        principal_id: "prn_b",
        kind: "bot",
        display_name: "Beta Desk",
        role: "bot",
        status: "active",
        joined_at: "2026-01-10T09:01:00Z",
      },
    ];
    const rosterRender = render(
      <Roster
        participants={participants}
        counts={{ participants: 2, contributions: 2 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    const alphaBtn = screen.getByRole("button", { name: /Alpha Desk/i });
    alphaBtn.focus();
    alphaBtn.blur();
    expect(document.activeElement).toBe(document.body);

    rosterRender.rerender(
      <Roster
        participants={[participants[1]!]}
        counts={{ participants: 1, contributions: 2 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    expect(document.activeElement).toBe(document.body);

    // Emptying roster clears stale tracking without stealing focus upon repopulation
    const betaBtn = screen.getByRole("button", { name: /Beta Desk/i });
    betaBtn.focus();
    rosterRender.rerender(
      <Roster
        participants={[]}
        counts={{ participants: 0, contributions: 0 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    rosterRender.rerender(
      <Roster
        participants={[participants[0]!]}
        counts={{ participants: 1, contributions: 1 }}
        selectedPrincipalId={null}
        onSelectPrincipal={() => {}}
      />,
    );
    expect(document.activeElement).toBe(document.body);
    rosterRender.unmount();

    // 4. Voluntary blur to whitespace in DispatchCard disarms focus restoration on later chip removal
    const contribution: DispatchContribution = {
      contribution_id: "ctb_blur_01",
      room_id: "room_night_wire",
      order: 1,
      author: { principal_id: "prn_wire", kind: "bot", display_name: "Desk Wire" },
      kind: "dispatch",
      title: "Blur chip test",
      summary: "Summary",
      body: "Body text.",
      status: "filed",
      revision: 1,
      created_at: "2026-01-15T14:30:00Z",
      evidence_ids: ["evd_1", "evd_2"],
    };
    const cardRender = render(<DispatchCard contribution={contribution} evidenceItems={[]} />);
    const chip1 = screen.getByRole("button", { name: "Missing source · evd_1" });
    chip1.focus();
    chip1.blur();
    expect(document.activeElement).toBe(document.body);

    cardRender.rerender(
      <DispatchCard
        contribution={{ ...contribution, evidence_ids: ["evd_2"] }}
        evidenceItems={[]}
      />,
    );
    expect(document.activeElement).toBe(document.body);
  });

  it("keeps PROFILE and revision details unbroken on narrow screens and satisfies reduced-motion and reflow CSS rules", () => {
    render(
      <NightWireShell
        productName="TerminalQ"
        state={{
          status: "ready",
          roomId: "room_night_wire",
          snapshot: cloneSnapshot(),
          notice: null,
        }}
      />,
    );

    const revSpan = document.querySelector(".nw-wire-rev");
    expect(revSpan?.textContent).toBe("Revision 7");
    expect(document.querySelector(".nw-wire-thread-id")?.textContent).toBe(
      "Profile night_wire · Revision 7",
    );

    const globalCss = readFileSync(resolve(WEB_ROOT, "src/styles/global.css"), "utf8");
    // Full-height flex column layout prevents SESSION footer / ask hint clipping at 1440x900
    expect(globalCss).toContain("height: 100dvh;");
    expect(globalCss).toContain("flex: 1 1 auto;");
    expect(globalCss).toContain("min-height: 0;");
    // Mobile 390px header keeps REV N together
    expect(globalCss).toContain(".nw-wire-rev {\n  white-space: nowrap;\n}");
    // Reduced motion disables animations, transitions, and smooth scrolling
    expect(globalCss).toContain("@media (prefers-reduced-motion: reduce)");
    expect(globalCss).toContain("scroll-behavior: auto;");
    expect(globalCss).toContain("animation: none !important;");
    expect(globalCss).toContain("transition: none !important;");
    // Focus indicators, forced colors, sticky scroll padding, 24px minimum target sizes, and 320px reflow
    expect(globalCss).toContain(":focus-visible");
    expect(globalCss).toContain("@media (forced-colors: active)");
    expect(globalCss).toContain("scroll-padding-block-end: 140px;");
    expect(globalCss).toContain("scroll-padding-block-end: 200px;");
    expect(globalCss).toContain("min-height: var(--nw-touch-min);");
    expect(globalCss).toContain("@media (max-width: 880px)");
    expect(globalCss).toContain("@media (max-width: 560px)");
    expect(globalCss).toContain("@media (max-width: 360px)");
  });

  it("records the manual VoiceOver and Orca accessibility release checklist in docs/accessibility-checklist.md", () => {
    const checklistPath = resolve(REPO_ROOT, "docs/accessibility-checklist.md");
    expect(existsSync(checklistPath)).toBe(true);
    const content = readFileSync(checklistPath, "utf8");
    expect(content).toContain("WCAG 2.2 AA");
    expect(content).toContain("VoiceOver");
    expect(content).toContain("Orca");
    expect(content).toContain("prefers-reduced-motion");
    expect(content).toContain("320");
    expect(content).toContain("Focus preservation");
  });
});
