import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  RoomComposer,
  type ComposerMember,
  type ComposerMessageCreateRequest,
  type ComposerMessageCreated,
  type ComposerPolicy,
  type ComposerPreviewData,
  type ComposerPreviewTransport,
} from "../src/components/RoomComposer";
import { SlashCommandMenu } from "../src/components/SlashCommandMenu";

afterEach(() => {
  cleanup();
});

const ROOM_ID = "room_research_desk";

const BASE_POLICY: ComposerPolicy = {
  room_kind: "persistent",
  room_status: "active",
  reply_policy: {
    mode: "coordinator_opt_in",
    allow_broadcast: true,
    allow_handoffs: true,
    coordinator_principal_id: "prn_atlas_bot",
  },
  execution_limits: {
    max_bot_replies_per_message: 4,
  },
  policy_revision: 2,
  roster_revision: 3,
};

const MEMBERS: readonly ComposerMember[] = [
  {
    principal_id: "prn_owner_human",
    kind: "human",
    display_name: "Desk Owner",
    handle: "@owner",
    room_role: "owner",
    status: "active",
  },
  {
    principal_id: "prn_atlas_bot",
    kind: "bot",
    display_name: "Atlas",
    handle: "@atlas",
    room_role: "member",
    status: "active",
    description: "Desk Chief synthesis",
  },
];

function createStubTransport(): ComposerPreviewTransport {
  const preview: ComposerPreviewData = {
    room_id: ROOM_ID,
    roster_revision: BASE_POLICY.roster_revision,
    policy_revision: BASE_POLICY.policy_revision,
    addressing_mode: "default_policy",
    audience: [
      {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Desk Owner",
        handle: "@owner",
        room_role: "owner",
        reason: "room_member",
        eligible_to_respond: false,
      },
      {
        principal_id: "prn_atlas_bot",
        kind: "bot",
        display_name: "Atlas",
        handle: "@atlas",
        room_role: "member",
        reason: "coordinator_policy",
        eligible_to_respond: true,
      },
    ],
    responders: [
      {
        principal_id: "prn_atlas_bot",
        kind: "bot",
        display_name: "Atlas",
        handle: "@atlas",
        room_role: "member",
        reason: "coordinator_policy",
        eligible_to_respond: true,
      },
    ],
    ambiguous_mentions: [],
    broadcast_bound_exceeded: false,
    display_filter_ignored: true,
    estimated_bot_runs: 1,
  };

  return {
    previewMessage: vi.fn(async () => preview),
    createMessage: vi.fn(
      async (_roomId: string, request: ComposerMessageCreateRequest): Promise<ComposerMessageCreated> => ({
        contribution: {
          contribution_id: "cnt_slash_1",
          room_id: ROOM_ID,
          order: 1,
          author: {
            principal_id: "prn_owner_human",
            kind: "human",
            display_name: "Desk Owner",
            handle: "@owner",
          },
          kind: "message",
          title: "Slash workflow",
          summary: request.body,
          body: request.body,
          status: "filed",
          revision: 1,
          created_at: "2027-01-02T14:00:00Z",
          evidence_ids: [],
        },
        room_revision: 4,
        watermark: {
          event_seq: 1,
          captured_at: "2027-01-02T14:00:00Z",
        },
        idempotent_replay: false,
      }),
    ),
  };
}

function renderComposer() {
  const transport = createStubTransport();
  render(
    <RoomComposer
      roomId={ROOM_ID}
      roomTitle="Night Wire Desk"
      policy={BASE_POLICY}
      members={MEMBERS}
      transport={transport}
      canAttachDocuments={false}
    />,
  );
  const textarea = screen.getByLabelText("Draft message") as HTMLTextAreaElement;
  return { textarea, transport };
}

function typeInto(textarea: HTMLTextAreaElement, value: string, cursor = value.length) {
  fireEvent.change(textarea, {
    target: { value, selectionStart: cursor, selectionEnd: cursor },
  });
}

describe("RoomComposer slash-command workflows", () => {
  it("opens an accessible ARIA listbox with all 4 research workflows when typing '/' at message start", () => {
    const { textarea } = renderComposer();
    typeInto(textarea, "/");

    const listbox = screen.getByTestId("composer-slash-popover");
    expect(listbox.getAttribute("role")).toBe("listbox");
    expect(listbox.getAttribute("aria-label")).toBe("Research slash commands");

    expect(textarea.getAttribute("role")).toBe("combobox");
    expect(textarea.getAttribute("aria-expanded")).toBe("true");
    expect(textarea.getAttribute("aria-controls")).toBe(listbox.id);
    expect(textarea.getAttribute("aria-autocomplete")).toBe("list");

    const options = within(listbox).getAllByRole("option");
    expect(options).toHaveLength(4);
    expect(options.map((el) => el.getAttribute("data-slash-option"))).toEqual([
      "/brief",
      "/compare",
      "/earnings",
      "/macro",
    ]);

    expect(options[0]!.getAttribute("aria-selected")).toBe("true");
    expect(textarea.getAttribute("aria-activedescendant")).toBe(options[0]!.id);
    expect(options[0]!.textContent).toContain("/brief <TICKER>");
    expect(options[1]!.textContent).toContain("/compare <T1> <T2...>");
    expect(options[2]!.textContent).toContain("/earnings <TICKER>");
    expect(options[3]!.textContent).toContain("/macro");
  });

  it("supports ArrowDown, ArrowUp, Enter, and Tab keyboard selection for all 4 workflows", () => {
    const { textarea } = renderComposer();

    // Select /compare via ArrowDown + Enter
    typeInto(textarea, "/");
    fireEvent.keyDown(textarea, { key: "ArrowDown" });
    let options = within(screen.getByTestId("composer-slash-popover")).getAllByRole("option");
    expect(options[1]!.getAttribute("aria-selected")).toBe("true");
    expect(textarea.getAttribute("aria-activedescendant")).toBe(options[1]!.id);

    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(textarea.value).toBe("/compare ");
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();

    // Select /macro via ArrowUp wrap-around + Enter
    typeInto(textarea, "/");
    fireEvent.keyDown(textarea, { key: "ArrowUp" });
    options = within(screen.getByTestId("composer-slash-popover")).getAllByRole("option");
    expect(options[3]!.getAttribute("aria-selected")).toBe("true");
    expect(textarea.getAttribute("aria-activedescendant")).toBe(options[3]!.id);

    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(textarea.value).toBe("/macro");
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();

    // Select /earnings via prefix filter + Tab
    typeInto(textarea, "/ea");
    options = within(screen.getByTestId("composer-slash-popover")).getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0]!.getAttribute("data-slash-option")).toBe("/earnings");

    fireEvent.keyDown(textarea, { key: "Tab" });
    expect(textarea.value).toBe("/earnings ");
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();

    // Select /brief via click with leading whitespace preserved
    typeInto(textarea, "  /br");
    const briefOption = within(screen.getByTestId("composer-slash-popover")).getByRole("option");
    expect(briefOption.getAttribute("data-slash-option")).toBe("/brief");
    fireEvent.click(briefOption);
    expect(textarea.value).toBe("  /brief ");
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();

    // Selecting before existing whitespace does not insert a duplicate space
    typeInto(textarea, "/br NVDA", 3);
    const briefBeforeSpace = within(screen.getByTestId("composer-slash-popover")).getByRole("option");
    fireEvent.click(briefBeforeSpace);
    expect(textarea.value).toBe("/brief NVDA");
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();
  });

  it("does not intercept Shift+Tab or Shift+Enter when the slash menu is open", () => {
    const { textarea } = renderComposer();
    typeInto(textarea, "/");
    expect(screen.getByTestId("composer-slash-popover")).toBeTruthy();

    const shiftTabNotCancelled = fireEvent.keyDown(textarea, { key: "Tab", shiftKey: true });
    expect(shiftTabNotCancelled).toBe(true);
    expect(textarea.value).toBe("/");
    expect(screen.getByTestId("composer-slash-popover")).toBeTruthy();

    const shiftEnterNotCancelled = fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(shiftEnterNotCancelled).toBe(true);
    expect(textarea.value).toBe("/");
    expect(screen.getByTestId("composer-slash-popover")).toBeTruthy();
  });

  it("dismisses the slash menu on Escape without erasing the draft", () => {
    const { textarea } = renderComposer();
    typeInto(textarea, "/br");
    expect(screen.getByTestId("composer-slash-popover")).toBeTruthy();

    fireEvent.keyDown(textarea, { key: "Escape" });
    expect(screen.queryByTestId("composer-slash-popover")).toBeNull();
    expect(textarea.value).toBe("/br");
    expect(textarea.getAttribute("aria-expanded")).toBeNull();

    // Typing another matching character re-opens the menu
    typeInto(textarea, "/bri");
    expect(screen.getByTestId("composer-slash-popover")).toBeTruthy();
  });

  it("never opens the slash menu or shows validation for URLs, paths, or mid-sentence slashes", () => {
    const { textarea } = renderComposer();

    const nonTriggerInputs = [
      "https://example.com/brief",
      "http://127.0.0.1:7313/macro",
      "Please run /brief NVDA after checking this",
      "Compare P/E ratio and Q1/Q2 revenue",
      "/usr/local/bin/tq",
      "//comment line",
      "Line one\n/brief",
      "/unknown",
    ];

    for (const input of nonTriggerInputs) {
      typeInto(textarea, input);
      expect(screen.queryByTestId("composer-slash-popover")).toBeNull();
      expect(screen.queryByTestId("composer-slash-validation")).toBeNull();
    }
  });

  it("renders inline syntax hints and ticker validation errors without swallowing ordinary prose", () => {
    const { textarea } = renderComposer();

    // /brief missing ticker -> hint; valid ticker -> cleared; invalid ticker -> error
    typeInto(textarea, "/brief ");
    const briefHint = screen.getByTestId("composer-slash-validation");
    expect(briefHint.getAttribute("role")).toBe("status");
    expect(briefHint.getAttribute("data-severity")).toBe("hint");
    expect(briefHint.textContent).toContain("/brief <TICKER>");

    typeInto(textarea, "/brief NVDA");
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();

    typeInto(textarea, "/brief BRK.B");
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();

    typeInto(textarea, "/brief 123!");
    const briefError = screen.getByTestId("composer-slash-validation");
    expect(briefError.getAttribute("role")).toBe("alert");
    expect(briefError.getAttribute("data-severity")).toBe("error");
    expect(briefError.textContent).toContain('Invalid ticker "123!"');

    typeInto(textarea, "/brief NVDA AMD");
    expect(screen.getByTestId("composer-slash-validation").getAttribute("role")).toBe("alert");

    // /compare validation
    typeInto(textarea, "/compare NVDA");
    expect(screen.getByTestId("composer-slash-validation").getAttribute("data-severity")).toBe("hint");

    typeInto(textarea, "/compare NVDA AMD SOXX");
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();

    typeInto(textarea, "/compare NVDA NVDA");
    expect(screen.getByTestId("composer-slash-validation").textContent).toContain(
      'Duplicate ticker "NVDA"',
    );

    typeInto(textarea, "/compare NVDA 999!");
    expect(screen.getByTestId("composer-slash-validation").textContent).toContain(
      'Invalid ticker "999!"',
    );

    // /earnings validation
    typeInto(textarea, "/earnings ");
    expect(screen.getByTestId("composer-slash-validation").getAttribute("data-severity")).toBe("hint");

    typeInto(textarea, "/earnings AAPL");
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();

    typeInto(textarea, "/earnings $bad");
    expect(screen.getByTestId("composer-slash-validation").getAttribute("role")).toBe("alert");

    // /macro validation
    typeInto(textarea, "/macro");
    fireEvent.keyDown(textarea, { key: "Escape" });
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();

    typeInto(textarea, "/macro extra");
    expect(screen.getByTestId("composer-slash-validation").textContent).toContain(
      "/macro takes no ticker arguments",
    );

    // Ordinary prose never shows validation
    typeInto(textarea, "Review NVDA and AMD earnings before Friday.");
    expect(screen.queryByTestId("composer-slash-validation")).toBeNull();
  });

  it("renders SlashCommandMenu as a pure presentational component", () => {
    const onSelect = vi.fn();
    render(
      <SlashCommandMenu
        listboxId="slash-list"
        open={true}
        options={[
          {
            id: "slash-list-brief",
            command: "/brief",
            syntax: "/brief <TICKER>",
            description: "Run a specialist research sweep on one ticker",
            example: "/brief NVDA",
          },
        ]}
        activeIndex={0}
        onSelect={onSelect}
        validationId="slash-val"
        validation={null}
      />,
    );

    const option = screen.getByRole("option");
    expect(option.getAttribute("aria-selected")).toBe("true");
    fireEvent.click(option);
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenCalledWith(
      expect.objectContaining({ command: "/brief", syntax: "/brief <TICKER>" }),
    );
  });
});
