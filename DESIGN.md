# DESIGN.md — TerminalQ Standalone

Authoritative UI taste and interaction rules for TerminalQ Standalone. These rules apply on top of the flat Night Wire carbon/amber token system (`apps/web/src/nightwire/tokens.css`, zero CSS gradients, zero `box-shadow`, `0px` radii).

> **Relationship to `docs/provenance/DESIGN.md`:** `docs/provenance/DESIGN.md` is an immutable checksummed design archive (never edit it). Where live room chat UX diverges from the early static dispatch-stack mockup (notably chronological Slack/Discord/Telegram chat flow under **Interaction**), this root `DESIGN.md` takes precedence.

## Surfaces

- **Bots discovery uses a prominent amber-bordered button, illustrated character portraits (`BotAvatar`), and an inline `⚙` settings gear on every bot entry.**
  Why: Bots are the primary interactive entities in rooms, so finding, visually distinguishing, and configuring them should be immediate without hunting through secondary menus.
  <!-- 2026-12-27: "the bot button should be a little bit more prominent. And we'd like to make it so that we can create little bot characters for each bot for you to choose from." / "on each of the bots, there should be a little setting icon where we can tweak some of these settings" -->

- **Bot and agent creation/configuration modals use a two-column RPG Character Sheet layout (`BotCharacterSheetModal`) with flat opaque Night Wire surfaces.**
  Left column: fixed character card with portrait, avatar picker, functional attribute stat bars + total points, capability badges, and class presets. Right column: tabbed loadout pane (`Identity & Prompt`, `Internet & Egress`, `Tools & Skills`, `Plugins & MCPs`, `Heartbeat`, `Catalog`). Always give modal shells an opaque carbon surface (`--nw-rail-bg`) and amber hairline border (`--nw-hairline-amber`), dark styled `<select>`/input controls (`--nw-card-bg`, `--nw-bone`), and zero gradients or drop shadows.
  Why: Framing dense agent configuration (attributes, prompt, egress policy, tools, skills, plugins, MCPs, heartbeat) as a character sheet and equipment loadout makes it scannable and intuitive to tweak.
  <!-- 2026-12-27: "The creation window should look similar to a creation window in a game where we're setting attributes for the bot." + confirmed full RPG character sheet -->

## Spacing & layout

- **Keep secondary room and composer controls collapsed behind a single icon trigger popover instead of a permanently visible strip.**
  Reply policy, responder selection, and broadcast mode live inside the Room Controls popover rather than occupying persistent chrome above the composer.
  Why: Keeps the chat workspace uncluttered rather than putting configuration controls permanently in front of the reader.
  <!-- 2026-12-27: "Also, the room policy, select responder, and broadcast, I would want that to be a button that I can press that will give me the option for controlling the room rather than having that information in front of me." -->

- **Consolidate Rooms and the active room's Desk/Participants into a single left-rail tree.**
  Show `Rooms` at the top level of the left panel; expanding/selecting a room reveals its bots and participants indented underneath, with adding participants as a secondary action. Do not split Rooms and Desk into separate competing panels.
  Why: Frees horizontal and vertical workspace area for the main chat pane and future widgets.
  <!-- 2026-12-27: "It would just be one panel that has the rooms as like a heading, the name of the different rooms, and then underneath the room, if you click on the room, you should be able to see... what the desk is for that... That way you can free up some more space because we want to have more space for some of the widgets" -->

- **Collapse Privacy, Rooms, and Inspector triggers into a single masthead hamburger menu at mobile widths (`<= 768px`).**
  Never render separate unaligned top-bar buttons for Privacy, Rooms, and Inspector on narrow mobile viewports (`390×844`).
  Enforced by: `apps/web/e2e/night-wire-interactions.spec.ts` (mobile `390×844` hamburger & zero-overflow check).
  Why: Multiple separate top-bar controls misalign and crowd narrow mobile headers.
  <!-- 2026-12-27: "the privacy room and Inspector, I need to be hidden behind a hamburger button, because as you notice, they're not aligned." -->

- **Keep the chat composer Send button horizontally inline next to the text input at all viewport widths.**
  `.tq-composer-row` keeps the controls trigger, textarea, and `.tq-composer-send-btn` on a single non-wrapping horizontal row (`align-items: center`) on desktop and mobile; never allow the Send button to wrap beneath the input.
  Enforced by: `apps/web/e2e/night-wire-interactions.spec.ts` (desktop and `390×844` bounding-box alignment check).
  Why: Users expect a chat send button directly beside the input (Slack/Telegram/iMessage pattern) so it stays visually coupled and thumb-reachable on mobile.
  <!-- 2026-12-27: "Also, the send button is not aligned next to the text box." -->

## Interaction

- **Use monochrome inline SVG icons (`13–16px`) with accessible names and hover tooltips (`aria-label` + `title`/`data-tooltip`) — never visible word labels — for self-evident actions and compact panel tabs.**
  Applies to composer Send (never label it `"File"`), Inspector tabs (`Overview`, `Bot Spec`, `Evidence`, `Receipts`, `Search & Pins`), Close, Settings, and similar obvious chrome buttons.
  Enforced by: `apps/web/tests/rooms-inspector-a11y.test.tsx`.
  Why: Obvious controls do not need text cluttering the button, and tooltips explain compact tabs on hover without eating horizontal space.
  <!-- 2026-12-27: "You have words next to symbols like file, which I think you mean to say enter, but it should just be an icon. We don't need it's like an obvious thing..." / "inspector where it says overview, bot spec, evidence, receipts, I think I want those to be icons with a hover over them telling you what they are." -->

- **Render main room chat chronologically like Slack, Discord, or Telegram: single-bot replies always appear inline, never collapsed as a thread.**
  Human messages and 1-on-1 / single-bot replies render directly inline in the main stream. Only multi-specialist fan-outs (2+ specialist dispatches on a single turn) tuck under an expandable `N specialist replies` thread bar, always positioned *after* the visible parent message.
  Enforced by: `apps/web/tests/chat_threads.test.tsx`.
  Why: Readers should immediately see what a bot replied on the first turn instead of clicking open a collapsed thread to discover what was said.
  <!-- 2026-12-27: "I think we still want to have a chat room like feel in the main pane" / "If we imagine what Slack looks like, you're talking to another person, the thread starts after the first message. It should not start directly as a thread and you can't see what's going to be said." / "Try to make this closer to how Slack or Discord or Telegram would look." -->

- **Typing `@` in any room composer opens an inline autocomplete popover showing each bot's avatar, handle, and brief role description.**
  Keep the popover keyboard-navigable (Arrow keys, Enter/Tab, Escape) and IME-safe.
  Why: Showing brief role descriptions inline prevents users from having to memorize which specialist handles which domain.
  <!-- 2026-12-27: "when I do a at sign, it should show me the options of who I can add and maybe that brief description of what the bots do." -->

- **Auto-scroll chat streams on incoming bot replies only when the reader is within `120px` of the bottom; otherwise preserve scroll offset and show a `"↓ New reply"` jump pill.**
  Enforced by: `apps/web/e2e/night-wire-interactions.spec.ts`.
  Why: Prevents yanking the viewport away while reading earlier messages while still signaling that a new reply landed.
  <!-- 2026-12-27: Confirmed PRD-10 OQ004 selection -->
