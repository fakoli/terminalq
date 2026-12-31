---
name: TerminalQ
description: A quiet professional workspace for room conversations and evidence.
colors:
  canvas: "#FFFFFF"
  rail-bg: "#F1F4F8"
  panel-bg: "#FCFDFF"
  card-bg: "#FFFFFF"
  ask-bg: "#FFFFFF"
  input-bg: "#FFFFFF"
  hover-bg: "#EDF2FA"
  agent-hover-bg: "#E6EDF7"
  agent-selected-bg: "#DEE8FA"
  mark-bg: "#E7ECF4"
  skeleton-fill: "#E6EBF2"
  skeleton-stroke: "#CBD5E0"
  masthead: "#FFFFFF"
  masthead-ink: "#192941"
  mast-rule: "#DFE5EC"
  mast-ink-dim: "#52657B"
  mast-badge-rule: "#BDCCE0"
  mast-ink-soft: "#2D3E53"
  mast-privacy-bg: "#EDF2FA"
  accent: "#2851AA"
  profile-bg: "#F8FAFD"
  accent-hover: "#1B408D"
  accent-dim: "#345591"
  accent-tint: "#EDF2FA"
  ink: "#192941"
  copy: "#2D3E53"
  dim: "#506177"
  micro: "#52657B"
  muted: "#506177"
  dim-strong: "#344762"
  placeholder: "#5A6B80"
  hairline: "#DFE5EC"
  hairline-subtle: "#E8EDF3"
  hairline-accent: "#A5BBE3"
  field-edge: "#788CA3"
  system-blue: "#2851AA"
  system-blue-border: "#839FCE"
  blue-card-bg: "#F5F8FF"
  positive-green: "#146A51"
  positive-green-hover: "#0F573F"
  positive-border: "#80B4A2"
  green-card-bg: "#EBF7F1"
  action-ink: "#FFFFFF"
  dissent-red: "#9E383B"
  dissent-ink: "#733034"
  dissent-detent-ink: "#FFFFFF"
  dissent-tint: "#FFF5F3"
  dissent-card-tint: "#FFF5F3"
  dissent-card-hover: "#FFEEEB"
  dissent-border: "#C68382"
  dissent-flag-border: "#C68382"
  red-card-bg: "#FFF5F3"
  watching: "#52657B"
  scroll-thumb: "#7F90A3"
  scrim: "rgba(25, 41, 65, 0.38)"
  toast-bg: "#FFFFFF"
typography:
  lede:
    fontFamily: '"Lato", system-ui, -apple-system, "Segoe UI", sans-serif'
    fontSize: "25px"
    fontWeight: 700
    lineHeight: 1.18
    letterSpacing: "-0.024em"
  question:
    fontSize: "19px"
    fontWeight: 700
    lineHeight: 1.3
    letterSpacing: "-0.012em"
  body:
    fontSize: "17px"
    fontWeight: 400
    lineHeight: 1.52
  ui-base:
    fontSize: "15px"
    lineHeight: 1.5
  note:
    fontSize: "14px"
  label:
    fontSize: "13px"
  query:
    fontFamily: '"Azeret Mono", ui-monospace, monospace'
    fontSize: "13px"
    lineHeight: 1.6
rounded:
  radius: "8px"
  composer: "12px"
  modal: "16px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
components:
  button-primary:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.action-ink}"
    rounded: "{rounded.radius}"
    padding: "4px 10px"
    typography: "{typography.label}"
  button-secondary:
    textColor: "{colors.accent}"
    rounded: "{rounded.radius}"
    padding: "4px 10px"
    typography: "{typography.label}"
  button-danger:
    textColor: "{colors.dissent-red}"
    rounded: "{rounded.radius}"
    padding: "4px 10px"
    typography: "{typography.label}"
  room-selected:
    backgroundColor: "{colors.agent-selected-bg}"
    textColor: "{colors.accent}"
    rounded: "{rounded.radius}"
    padding: "10px 8px"
    typography: "{typography.note}"
  ask:
    backgroundColor: "{colors.input-bg}"
    textColor: "{colors.ink}"
    rounded: "{rounded.composer}"
    padding: "8px 10px 8px 15px"
  source:
    textColor: "{colors.accent}"
    typography: "{typography.label}"
  dissent:
    backgroundColor: "{colors.dissent-tint}"
    textColor: "{colors.copy}"
    rounded: "{rounded.radius}"
    padding: "12px 16px"
  analysis-toggle:
    textColor: "{colors.accent}"
    typography: "{typography.note}"
---

# Design System: TerminalQ

## Overview

**Creative North Star: "Quiet professional workspace"**

Read a room as one conversation. A portrait in the margin identifies the speaker, a heading carries the conclusion and the inspector holds the evidence. Read down from the question to the brief, the disagreement and its sources.

This guide governs the appearance of both room shells and supersedes the visual styling in PRDs 06 and 10. Their behavior, accessibility and evidence requirements remain in force. Keep the checksummed archive in `docs/provenance/` unchanged.

**Key Characteristics:**

- One reading column between navigation and inspection.
- Three unboxed decision fields and a signed objection.
- A composer with Send beside the text at every width.

## Colors

White gives the conversation the brightest surface. Both room shells use the same palette in `apps/web/src/nightwire/tokens.css`, with each color key prefixed by `--nw-`.

### Primary

Use cobalt for actions, selection and keyboard focus. Pair a selected room’s pale blue fill with its selected state. Underline the active desk or inspector tab and increase its weight.

### Neutral

Keep navigation cool gray and the inspector almost white. Use navy for decisions and names, slate for prose and a quieter slate for metadata. Give input edges more contrast than dividers.

### Status

Use green for readiness and positive status, red for dissent, conflicts and destructive actions. Pair each with a sign, name or explicit status. A red signature on a pale coral field picks out the objection on desktop. On phones keep the signature and remove the field.

## Typography

Use self-hosted Lato in regular and bold with system fallbacks. Use Azeret Mono with a monospace fallback for exact queries. Keep actions in sentence case and preserve supplied names, tickers, codes and warnings verbatim.

### Hierarchy

- **Brief and question.** Lead with the question in bold. Give the reply headline the largest size and balance its lines. At 880px and below use 23px for the headline and 17px for the question.
- **Analysis.** Preserve paragraphs and let lines wrap. Use 16px on compact screens and on desktops up to 820px tall.
- **Controls and captions.** Use the UI size for room text, note for tabs and roles, label for timestamps and references. Align prices, dates, weights and versions with tabular numerals.

**The Attribution Rule.** Keep each conclusion, objection and receipt attached to its author even when the reader closes the thread.

## Layout

On desktop give Night Wire a 68px header, a flexible center and two independently scrollable rails. Navigation spans 225–274px and inspection 314–402px. At 1120px and below the rails narrow to 207px and 268px. Cap the reading column and composer at 810px. Use 8–12px between controls and 16–24px between groups. The 50px speaker margin leaves room for a 38px portrait.

At 880px and below, Night Wire shows one pane at a time with 16px reading gutters. Move the portrait inline and stack the decision fields between fine rules. General rooms switch at 768px. Keep long forms, transcripts and inspection panels scrollable within the viewport. Allow text to wrap at native zoom.

**First view.** At 1440×900 and 1120×800 the ready synthetic desk must show the question, brief, decision, signed dissent, citations and thread control alongside three ledger entries, the ledger toggle and disclaimer. At 390×844 and 320×844 keep the decision, full objection, sources and thread control above the dock. Limit the phone dock to 108px.

## Elevation & Depth

Use flat, opaque surfaces separated by tone and fine rules. Place dialogs over a translucent navy scrim. Avoid shadows, gradients and nested frames. Keep hover changes brief and honor reduced motion.

## Shapes

Use the standard radius for controls, selected rows and desktop dissent. Give the composer a wider curve and the dialog shell the widest. Keep portraits and presence dots circular. Let text and focus rings clear every edge.

## Components

**Header.** Keep a quiet wordmark, current room, pinned brief version where applicable, truthful synthetic/live mode and privacy count. Group exact session metadata and UTC opening time once. On phones use one menu for Rooms, Inspector and Privacy. Restore focus to a visible control.

**Workspace accounts.** In an enrolled workspace, keep sign-in to one column with visible labels and a password reveal control. Give password requirements next to the field. After a failed attempt keep the recovery instruction visible without echoing private input. Open account settings from the person’s initials. Keep People and Room access with the owner. Before joining, show the person their room, role and history boundary. Require explicit consent. If several invitations name the same person, keep the chosen role and invitation together through confirmation. Hide stale actions while a change is being confirmed. For read-only access, replace the composer with a clear explanation. Keep unsent text private to the signed-in person and room. Discard it when write access or the session ends.

**Research origin.** Keep the workspace mode in the header. Distinguish these cases in rooms, threads, briefs and saved results.

- **Scripted demo.** Keep the **Demo** label on the room and each scripted contribution, even in a live workspace. Only the host can load or clean up examples.
- **Live research.** Require a matching server record of the execution before describing a result as live. Preserve the original mode and outcome when reopening it.
- **Unavailable.** Say when the desk could not obtain a result. Preserve specific failure reasons and distinguish requests still in progress.

Readers need to know whether the desk actually investigated the question when they see the result on its own.
<!-- 2026-12-31 “I went through the fiction scenerios. I would like these to be real execution.” -->

**Managed test bed.** Give the owner the same reset choices in **My account → Preview reset** and on the host. **Keep member logins** (`terminalq-reset desk`) clears the desk and requires fresh room invitations. **Keep only my account** (`terminalq-reset owner`) also removes all member accounts. Preview rooms, messages, saved drafts, invitations and members in both places. Explain the effect on everyone and require typed `RESET` for either choice.

A presenter can reset the desk from either place and know whose sign-in will still work.
<!-- 2026-12-31 “make it easy for me to reset aspect of the test bed.” “Both” “Empty desk while keeping member logins, or start over with the owner only” -->

Only the enrolled owner of an explicitly enabled test bed sees **Preview reset**. Open a separate view, default to keeping member logins and require identity confirmation. Bring focus to each step and restore it to the opener on Escape or Cancel. A new verification code replaces the previous one and returns focus to its field. Keep the dialog open during submission. Distinguish a scheduled restart from a completed reset. An uncertain response never triggers a second submission.

**Passkeys and email.** Lead with **Sign in with a passkey** when the browser and the workspace support it at the current address. Offer the localhost link only for a local workspace. If passkeys require HTTPS, explain where to open the workspace. Keep the password fields visible and let people cancel a device prompt. Put **Set up account** and **Forgot password?** after the form only when email is available. Use a single labeled code field that accepts paste and autofill. Move focus to the next input as the step changes. Keep actions reachable at 320px and announce failures without repeating any private input.

In **People**, group pending requests under **Access requests** with a count. Show a name and email beside **Review**. Keep the visitor’s reason inside the review, separate from the owner’s editable display name and username. Mark missing text in older requests. If the name is missing, identify **Review** by email and leave the name field empty for the owner. The email destination stays fixed. **Approve and invite** is the only approval action. Explain that room invitations are separate.

Focus the confirmation message when the owner chooses **Decline**. Delete the request only on confirmation. In the confirmation, Escape, Back and Cancel return to **Decline** with both edits intact. Leaving review returns focus to that person’s **Review** button, the remaining request list or **People** when empty. If a refresh removes the focused control, focus the request list or **People**. Leave focus alone when its target survives. While **People** is open, retry interrupted list reads without repeating a decision or sending email. Stop on loss of access. On return, restore focus only if it stayed on **People**. If setup delivery is uncertain, say the account exists and ask the member to check their inbox before a resend. Keep the selected person stable while the list changes.

In **My account**, show each passkey by its chosen name, site and date. Explain the effect on other devices before removal. Ask for verification immediately before a sensitive change. Show the recovery address only to its owner.

**Resend actions.** For every pending email step, put the resend action where the authorized person manages it. Show **Resend code** beside the setup, recovery or verification step. In **People** show **Awaiting setup** with **Resend setup email**. In **Room access** put **Resend invitation** beside **Revoke** for eligible recipients. Keep **Add member** disabled while a resend is in progress. Distinguish a saved invitation from a submitted email. Never claim inbox delivery.

Someone waiting for an email should be able to request it again without restarting the workflow.
<!-- 2026-12-31 “Resend for account setup, password recovery and room invitations, with a resend action” -->

**Rooms and desk.** Keep one room tree with the selected room’s members indented. Keep Desk and Rooms views for Night Wire. Reserve flexible width for the room and member names. Keep private, draft and unread states distinct. Use one visible Bots launcher, an inline settings gear and a separate information action per configurable bot. Keep roster selection distinct from addressing. In a general room, the owner’s name expands or collapses the bots they manage. Use a separate **Messages from** action to filter the owner’s posts. Selecting a bot filters the conversation to its posts. Selecting the room title, even in the current room, always restores all permitted messages. This gives readers a way back from either filter without changing the draft or its recipients. When another owner window creates a room, refresh the list without moving focus, changing rooms or replacing the draft. An invitation stays separate from joined rooms until the recipient accepts it.
<!-- 2026-12-30 “So you can click on my name and it will expand and you'll see the bots that are underneath it.” -->

**Messages.** Keep time order, roles and handles. Show single-bot replies inline. Put the collapsible group for two or more specialist replies after its parent. Preserve live progress, handoffs, stop and approval controls. Never synthesize a missing reply. For people who can post, reveal **Reply** on human and bot messages on hover or keyboard focus. Keep it visible on touch. Keep the parent visible while composing. Show each sent reply once beneath the original message in chronological order. Use one level of indentation even for replies to replies, so readers can follow the conversation without losing its context. A direct reply to a bot can address that bot without rewriting the author’s text. Distinguish bot availability, configuration status and an individual outcome.
<!-- 2026-12-30 “when I hit the reply button, it should show my reply underneath.” -->

**Brief.** Keep the rationale above the decision on desktop. Align the question and the reply with a speaker margin. Show stance, move and window as one group. On phones start the unabridged rationale collapsed behind **Read full analysis**. Keep the full dissent, references and thread reachable without opening it. Preserve user expansion on refresh. Underline an open citation and show its provenance inline. Open threads at the first reply. Incoming replies may follow the end only within 120px. Otherwise keep the reading position and show New reply.

**Composer.** In room messages and replies, offer **Paragraph** and **Heading 1–3** under **Format message** so authors can structure longer research without memorizing Markdown. Use the same rendering for **Preview** and posted text. Keep keyboard shortcuts for emphasis. Preserve literal code examples and render no remote images or raw HTML. Send stays beside the field at every width. Use an icon-only SVG button with an accessible name and a keyboard hint. Outline the field group on focus. Keep the desk Enter and slash shortcuts and the room Ctrl+Enter shortcut. Keep recipient, policy and broadcast controls in one popover. Preserve the audience preview, confirmation and invalidation behavior. Preserve @ completion with portraits, handles, roles, arrows, Enter/Tab, Escape and IME composition. The empty desk example fills a draft. Identify suggestions that submit immediately. In Night Wire, a successful send clears only the unchanged draft it submitted. Keep newer edits through retries. Sending or retrying a suggestion leaves the text field alone.
<!-- 2026-12-30 “format your actual response using different headings and things like that.” -->

**Saved views.** Retain the roster, filters, source provenance, watchlist, portfolio and ledger. Put exact IDs and revisions in Session details or source provenance. When there’s no submit handler, mark the input draft-only, keep its text and explain why Send is unavailable. Offer the same phone disclosure. Omit unavailable portfolio and thread controls.

**Market chart.** In live mode offer the owner a private chart from the header. Explain the external request before it runs. Candles and the closing price line share the same sessions. Differentiate rising and falling prices by fill and color, show the selected session’s values as text and make the selection keyboard accessible. Display source, retrieval time and gaps. Use server-supplied prices and scales.

**Price history.** Give bots separate choices for Market quotes and Price history. Show which site receives the ticker and period and who can see the answer. Keep personal chart selections private. Keep dates, provider, currency and incomplete-session warnings with the result. Show unavailable history as unavailable. Never fill missing prices with estimates. Changing a chart must never invoke a bot or publish to a room.

**Portfolio and versions.** Right-align tabular figures and keep the date, total, mandate, cap warning, target, counts and disclaimer. Activating a holding fills a draft. Highlight conflicts first. Keep all grouped source entries and the server count. Compare both versions side by side or per field on narrow screens. No strikethrough or client-side arithmetic.

**Inspector.** Show each bot’s name and availability on a flat, expandable button so people can check the room at a glance. Expand it to show role and permissions. Only the owner can pause an eligible responder in this room. Keep the desk chief, coordinator and last available responder on. Replace their switches with a short explanation for the owner so the room always has someone available to reply. Show a single close control when open, one reopen action when closed and icon-only tabs with accessible names and hints on hover and keyboard focus. Separate declared capability, effective permission, denial, processing destination and access limits. If the selected bot has no matching permission record, say so and keep the inspector focused on that bot. Preserve evidence, query, time, provenance, receipts, history boundaries and pins.
<!-- 2026-12-30 “have each one of those bots as a button you can click that'll drop down and give you its information.” “One of them should be automatically available.” -->

**Privacy.** Always identify the room and revision. Keep Services, Memory, Room privacy and Exports & deletion separate. Show active processing, sharing approval, paid limits and storage before implementation details. Stack labels over selectors when space runs out. Keep destructive actions distinct and preserve acknowledgements and warnings.

**Approvals.** Show the requester, action or summary, audience, processing destination and expiry above Approve once and Deny. Keep tool inputs and single-use limits visible. For sharing, require acknowledgement that publication cannot be undone. Clear it when the proposal ID, content fingerprint or revision changes. On conflict, move focus to the available refresh action.

**Tool receipts.** Keep the bot, tool version, execution status, approval state when supplied and mode visible when collapsed. Let the reader expand the outcome, cost, isolation, evidence, calculation lineage and warnings. Stack paired fields on phones. Zero cost says nothing about where a tool ran.

**Bot configuration.** For an existing bot, save the **Internet** switch immediately when it is the only access change. Say that it affects new requests in every room. Show saving, confirmation or failure so the owner knows when the change takes effect. If website, tool or plugin edits are pending, explain that **Save changes** applies them together with the switch. Keep restrictions visible. Use a two-column character sheet with the preview on the left and settings on the right. Retain the illustrated portrait, six portrait choices, four attributes, points, presets, access status and tool counts. Group Profile, Internet, Tools & skills, Plugins & MCP, Schedule and Catalog in a keyboard-operated tablist. Keep individual labels on switches and checkboxes. On phones let the preview collapse to reveal the active fields and keep Save reachable. Warn before a preset replaces draft settings. Show Off when scheduled checks are disabled, even with an interval selected.
<!-- 2026-12-30 “if I give a bot internet access, I kind of expect that to happen right away.” -->

**Website access.** Label plugin sites as allowed or blocked according to the current rule. Explain that the rule includes subdomains and that the list has no effect with All public sites. Flag actions that enable internet access in the draft.

**Catalog.** Adding an item changes the catalog immediately and selects it in the draft. Save the bot separately. Confirm deletion inline by name and explain that canceling bot edits won’t restore the item. Announce failures in the sheet and preserve the draft.

**Dialogs and exceptions.** One active layer. Focus enters it, Tab stays inside, Escape dismisses the topmost layer and focus returns. Label icon controls and provide keyboard and pointer hints. Name the affected resource and recovery first. Keep precise server reasons available. Announce pending, empty, deleted, revoked, stale and denied states accurately.

**Buttons and fields.** Fill the primary action with cobalt and darken it on hover. Outline secondary actions and tint them on hover. Use a red outline and name the scope for removal. Disable unavailable actions, keep their reason nearby and preserve the user’s draft.

## Do's and Don'ts

### Do:

- **Do** render server values, statuses, counts, judgments, mandate text and evidence verbatim through the typed API hooks.
- **Do** maintain 4.5∶1 text contrast, 3∶1 essential control and focus contrast, a visible 2px focus indicator and mobile targets of at least 36px.
- **Do** preserve audience, history grants, authorization and exact-action approvals through every layout change.

### Don't:

- **Don't** calculate financial results in the browser, infer permission from capability or present synthetic results as live.
- **Don't** hide dissent or sources inside the analysis, clip a warning or force horizontal page scrolling.

### Release checks

Use the authenticated synthetic backend, real responses and local fonts. Check the first views above, 960px, short landscape and 200% zoom. Exercise keyboard navigation, focus return, reduced motion, target sizes, internal scrolling and axe. Cover the expanded desk, saved views, version comparison, portfolio evidence, general room, inspector, failed bot, privacy and bot settings.

Use plain language for visible and accessible action names, activity labels and announcements. Identify the person, bot or request so readers can tell which action they’re taking without decoding internal names. Keep run and turn IDs in disclosed technical details. During review, flag developer jargon, competing visual elements, redundant controls and illegible type.
<!-- 2026-12-30 “Identify every developer-oriented label, competing visual element, redundant control, and illegible type treatment.” -->

Before replacing any visual baseline, require independent inspection of each unmasked candidate. Record the scope, findings, corrections and explicit decision. Rerun Playwright comparisons with updates disabled and the existing tolerance. A stable comparison alone cannot establish visual approval.
