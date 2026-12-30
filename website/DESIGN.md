---
name: TerminalQ website
description: The financial newspaper front page for terminalq.ai
colors:
  ink: "#232620"
  paper: "#F8F5EC"
  copy: "#363D33"
  muted: "#55584E"
  accent: "#98291E"
  rule: "#918D82"
  selection: "#F3D3BE"
  reverse: "#FFFFFF"
typography:
  masthead:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "clamp(4.5rem, 10vw, 8.9375rem)"
    fontWeight: 500
    lineHeight: 1.18
    letterSpacing: "-0.065em"
  headline:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "clamp(3rem, 4.74vw, 4.1875rem)"
    fontWeight: 500
    lineHeight: 1.03
    letterSpacing: "-0.045em"
  opinion:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "clamp(1.375rem, 1.92vw, 1.6875rem)"
    fontWeight: 500
    lineHeight: 1.3
    letterSpacing: "-0.025em"
  title:
    fontFamily: "Lato, sans-serif"
    fontSize: "1.3125rem"
    fontWeight: 700
    lineHeight: 1.25
  body:
    fontFamily: "Lato, sans-serif"
    fontSize: "1.0625rem"
    fontWeight: 400
    lineHeight: 1.5
  label:
    fontFamily: "Lato, sans-serif"
    fontSize: "1rem"
    fontWeight: 400
    lineHeight: 1.5
spacing:
  gutter: "clamp(1.25rem, 2.4vw, 2.125rem)"
components:
  sandbox:
    backgroundColor: "{colors.ink}"
    textColor: "{colors.reverse}"
    padding: "0.7rem 1.35rem"
  sandbox-hover:
    backgroundColor: "{colors.accent}"
  masthead:
    typography: "{typography.masthead}"
    textColor: "{colors.ink}"
  headline:
    typography: "{typography.headline}"
  opinion:
    typography: "{typography.opinion}"
  byline:
    typography: "{typography.label}"
    textColor: "{colors.muted}"
---

# TerminalQ website design system

## Overview

**Financial newspaper**

An investor should be able to read a conclusion, see who disagrees and check a figure before following any link. One sample question ties the front page to the real Night Wire desk.

This system covers the public website. The [workspace design](../DESIGN.md) governs the app shown in the screen captures.

- A centered masthead above a ruled edition line
- Named AI specialists with a visible dissent
- Sample figures accompanied by their context

## Colors

Ink and paper carry the page. The dark red accent picks out the disagreement, link states and keyboard focus. Muted text gives roles and captions less emphasis while keeping them readable.

## Typography

Spectral carries the masthead, lead story and opinions. Lato carries the navigation, evidence, bylines and instructions. Both families load locally under the [font license](public/fonts/OFL.txt).

### Hierarchy

The masthead tops out at 143px and the lead headline at 67px. Opinions use 22–27px type with 1.3 line spacing. Section titles use 21px bold. Body copy uses 17px with 1.5 line spacing and captions use 16px at default browser settings.

## Layout

Keep the front page within 81.25rem. Three columns become two at 68rem, with the evidence below. At 45rem the headline, views and evidence read in order. Use the phone capture up to 42rem. Stack the access links at 22.5rem.

## Elevation & Depth

Thin rules separate columns. Double rules mark a change of section. The page uses no shadows.

## Shapes

Square corners suit the flat paper surface. Round portraits identify each speaker.

## Components

- **Masthead and headline** carry the publication name and the editorial question. Keep the italic accent on the last phrase.
- **Bylines and opinions** pair an app portrait with a name and role. Attribute the objection in words as well as color.
- **Sandbox link** uses white on ink. Its background turns red on hover. Use a three-pixel outline with a five-pixel offset for keyboard focus. Reserve the arrow for a link and the plus or minus for the privacy disclosure. Give the expand icon an accessible name.
- **Request access** opens a dedicated page with the same wordmark, type and rules. On wide screens, put the explanation beside the form. At phone widths, put it first. Label all three fields, explain what the owner reviews and keep entered text until the sandbox confirms receipt. If delivery is uncertain, leave the fields in place for retry. Restore lost focus to **Send request** unless the visitor moved on. On success, clear the fields and focus the receipt heading. Keep the contact link available without JavaScript.
- **Sample chart** shows the investor’s limit in ink and the excess in red hatching. Keep both figures in text. On first view a 600ms reveal draws the rule and hatching. Respect reduced motion and leave the numbers still.

## Do’s and don’ts

- **Do** keep the sample label beside the figures.
- **Do** show the invitation requirement next to the sandbox link.
- **Don’t** imply that a client account can sign in before that service is available.
- **Don’t** put installation instructions, passwords or sign-in forms on the public site.
