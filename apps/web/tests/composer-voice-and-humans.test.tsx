import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  WAV_SAMPLE_RATE,
  downsampleTo16k,
  encodePcm16Wav,
  hasVoiceEnergy,
} from "../src/api/voiceWav";
import {
  RoomComposer,
  type ComposerMember,
  type ComposerMessageCreateRequest,
  type ComposerPolicy,
  type ComposerPreviewRequest,
  type ComposerPreviewTransport,
} from "../src/components/RoomComposer";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const ROOM_ID = "room_composer_four_btn";

const POLICY: ComposerPolicy = {
  room_kind: "persistent",
  room_status: "active",
  reply_policy: {
    mode: "coordinator_opt_in",
    allow_broadcast: false,
    allow_handoffs: true,
    coordinator_principal_id: "prn_atlas_bot",
  },
  execution_limits: { max_bot_replies_per_message: 4 },
  policy_revision: 1,
  roster_revision: 1,
};

const MEMBERS: readonly ComposerMember[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Owner",
    handle: "@owner",
    room_role: "owner",
    status: "active",
  },
  {
    principal_id: "prn_peer_human",
    kind: "human",
    display_name: "Alex",
    handle: "@alex",
    room_role: "member",
    status: "active",
  },
  {
    principal_id: "prn_atlas_bot",
    kind: "bot",
    display_name: "Atlas",
    handle: "@atlas",
    room_role: "member",
    status: "active",
  },
];

function createMockTransport() {
  const previewCalls: ComposerPreviewRequest[] = [];
  const createCalls: ComposerMessageCreateRequest[] = [];
  const transport: ComposerPreviewTransport = {
    previewMessage: async (_roomId, request) => {
      previewCalls.push(request);
      const humansOnly = Boolean(request.addressing.humans_only);
      const audience = (humansOnly
        ? MEMBERS.filter((m) => m.kind === "human")
        : MEMBERS
      ).map((m) => ({
        principal_id: m.principal_id,
        kind: m.kind,
        display_name: m.display_name,
        handle: m.handle,
        room_role: m.room_role,
        reason: "room_member" as const,
        eligible_to_respond: m.kind === "bot" && !humansOnly,
      }));
      const responders = humansOnly
        ? []
        : [
            {
              principal_id: "prn_atlas_bot",
              kind: "bot" as const,
              display_name: "Atlas",
              handle: "@atlas",
              room_role: "member" as const,
              reason: "coordinator_policy" as const,
              eligible_to_respond: true,
            },
          ];
      return {
        room_id: ROOM_ID,
        roster_revision: 1,
        policy_revision: 1,
        addressing_mode: request.addressing.mode,
        audience,
        responders,
        ambiguous_mentions: [],
        broadcast_bound_exceeded: false,
        display_filter_ignored: true,
        estimated_bot_runs: responders.length,
        ...(humansOnly ? { humans_only: true } : {}),
      };
    },
    createMessage: async (_roomId, request) => {
      createCalls.push(request);
      return {
        contribution: {
          contribution_id: "msg_humans_001",
          room_id: ROOM_ID,
          order: 1,
          author: {
            principal_id: "prn_owner_human",
            kind: "human",
            display_name: "Owner",
            handle: "@owner",
          },
          kind: "message",
          title: "",
          summary: "",
          body: request.body,
          status: "filed",
          revision: 1,
          created_at: "2027-01-01T00:00:00Z",
          evidence_ids: [],
        },
        room_revision: 2,
        watermark: { event_seq: 2, captured_at: "2027-01-01T00:00:00Z" },
        idempotent_replay: false,
      };
    },
  };
  return { transport, previewCalls, createCalls };
}

describe("RoomComposer 4-button layout, Humans-only toggle, and Anvil Voice WAV encoding", () => {
  it("renders exactly 4 buttons inside the text bar and places Room controls + Format below it", () => {
    const { transport } = createMockTransport();
    const { container } = render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Dev Lounge"
        policy={POLICY}
        members={MEMBERS}
        transport={transport}
      />,
    );

    const inputRow = container.querySelector(".tq-composer-input-row");
    expect(inputRow).not.toBeNull();
    const inputButtons = Array.from(inputRow!.querySelectorAll("button"));
    expect(inputButtons).toHaveLength(4);
    expect(inputButtons[0]?.getAttribute("data-testid")).toBe("composer-emoji-btn");
    expect(inputButtons[1]?.getAttribute("data-testid")).toBe("composer-audience-toggle");
    expect(inputButtons[2]?.getAttribute("data-testid")).toBe("composer-voice-btn");
    expect(inputButtons[3]?.classList.contains("tq-composer-send-btn")).toBe(true);
    for (const btn of inputButtons) {
      expect(btn.textContent?.trim()).toBe("");
      expect((btn.getAttribute("data-tooltip") ?? "").trim().length).toBeGreaterThan(0);
    }

    const metaRow = container.querySelector(".tq-composer-meta-row");
    expect(metaRow).not.toBeNull();
    const controlsBtn = metaRow!.querySelector('[data-testid="room-controls-button"]');
    const formatBtn = metaRow!.querySelector(".tq-format-trigger");
    expect(controlsBtn).not.toBeNull();
    expect(formatBtn).not.toBeNull();
    expect(controlsBtn!.textContent?.trim()).toBe("");
    expect((controlsBtn!.getAttribute("data-tooltip") ?? "").trim().length).toBeGreaterThan(0);
    expect(formatBtn!.textContent?.trim()).toBe("");
    expect((formatBtn!.getAttribute("data-tooltip") ?? "").trim().length).toBeGreaterThan(0);
  });

  it("toggles between Humans + Agents and Humans-only and sends humans_only: true", async () => {
    const { transport, previewCalls, createCalls } = createMockTransport();
    render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Dev Lounge"
        policy={POLICY}
        members={MEMBERS}
        transport={transport}
      />,
    );

    const toggle = screen.getByTestId("composer-audience-toggle");
    // Default: pressed (Humans + Agents ON), icon-only with hover tooltip
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(toggle.textContent?.trim()).toBe("");
    expect(toggle.getAttribute("data-tooltip")).toContain("Humans + Agents");
    expect(screen.getByTestId("composer-desk-swarm-btn")).toBeTruthy();

    // Toggle to Humans-only
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    expect(toggle.textContent?.trim()).toBe("");
    expect(toggle.getAttribute("data-tooltip")).toContain("Humans only");
    expect(screen.queryByTestId("composer-desk-swarm-btn")).toBeNull();

    const textarea = screen.getByLabelText("Draft message");
    fireEvent.change(textarea, { target: { value: "Side note for humans only." } });

    await waitFor(() => {
      expect(previewCalls.some((c) => c.addressing.humans_only === true)).toBe(true);
    });

    expect(screen.getByText(/Visible only to 2 humans in Dev Lounge/i)).toBeTruthy();

    const sendBtn = screen.getByRole("button", { name: "Send" });
    await waitFor(() => {
      expect((sendBtn as HTMLButtonElement).disabled).toBe(false);
    });
    fireEvent.click(sendBtn);

    await waitFor(() => {
      expect(createCalls).toHaveLength(1);
    });
    expect(createCalls[0]?.addressing.humans_only).toBe(true);
  });

  it("opens the emoji picker directly from the text bar emoji button", () => {
    const { transport } = createMockTransport();
    render(
      <RoomComposer
        roomId={ROOM_ID}
        roomTitle="Dev Lounge"
        policy={POLICY}
        members={MEMBERS}
        transport={transport}
      />,
    );

    expect(screen.queryByTestId("composer-emoji-popover")).toBeNull();
    fireEvent.click(screen.getByTestId("composer-emoji-btn"));
    expect(screen.getByTestId("composer-emoji-popover")).toBeTruthy();
  });

  it("encodes valid 16 kHz PCM16 RIFF/WAVE bytes and distinguishes silence from speech", () => {
    const silence = new Float32Array(1600);
    expect(hasVoiceEnergy(silence)).toBe(false);

    const tone48k = new Float32Array(48_000);
    for (let i = 0; i < tone48k.length; i += 1) {
      tone48k[i] = Math.sin((2 * Math.PI * 440 * i) / 48_000) * 0.35;
    }
    const downsampled = downsampleTo16k(tone48k, 48_000, WAV_SAMPLE_RATE);
    expect(downsampled.length).toBe(WAV_SAMPLE_RATE);
    expect(hasVoiceEnergy(downsampled)).toBe(true);

    const wav = encodePcm16Wav(downsampled, WAV_SAMPLE_RATE);
    expect(wav.byteLength).toBe(44 + WAV_SAMPLE_RATE * 2);
    expect(String.fromCharCode(wav[0]!, wav[1]!, wav[2]!, wav[3]!)).toBe("RIFF");
    expect(String.fromCharCode(wav[8]!, wav[9]!, wav[10]!, wav[11]!)).toBe("WAVE");
  });
});
