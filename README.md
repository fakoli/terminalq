# TerminalQ

TerminalQ is a local-first research workspace. Ask a question in a room,
bring in a specialist, and follow the reply back to its sources. Invite
colleagues to a discussion while keeping your portfolio and chart lookups
private. TerminalQ has no trading or money movement controls.

![Night Wire showing a research question, the desk’s answer and specialist discussion](apps/web/e2e/night-wire-baselines/night-wire-1440x900-chromium.png)

*Night Wire uses synthetic research and illustrative holdings in this example.*

## Start locally

From the repository root, use Rust 1.85 or newer. The browser app is embedded
in the binary. A first build needs access to the locked dependencies.

```sh
cargo build --locked --bin tq
./target/debug/tq setup --mode synthetic
./target/debug/tq start --mode synthetic
```

The launcher opens a local browser. In a fresh workspace, choose **Try a
draft** and send the example AAPL question. Open **5 specialist replies**
and inspect a source. In **Brief**, switch the mandate
from Balanced to Active and compare the two briefings. Both versions stay
available. These are scripted scenarios. Synthetic research makes no
external calls and needs no provider credentials.

For a team trial, use [workspace accounts](#workspace-accounts) below.
For real model requests and market data, see [live mode](#live-mode).
Use `./target/debug/tq` wherever the examples below say `tq` unless it is
already on your path.

## Product direction

Use a general room for a conversation with people and bots. Night Wire is
the owner's research desk. It keeps the decision, mandate, dissent, portfolio
constraints and evidence together. On a phone, **Read full analysis** opens
the longer rationale.

### Workspace accounts

For a separate preview with real sign-in and synthetic research data, run
these commands from the repository root. Choose an unused home directory.

```sh
cargo build --locked --bin tq
./target/debug/tq setup --accounts --mode synthetic --home ~/.tq-preview
./target/debug/tq start --mode synthetic --home ~/.tq-preview --port 0
```

Create the owner once in a local terminal. Choose a username of 3–32 letters,
digits, underscores or hyphens starting with an ASCII letter. Use a password
of 15–128 characters. Open the loopback URL printed by `start`. On subsequent
runs use just the last command. Workspaces without accounts keep the launcher.

1. Open **My account** from your initials and choose **Add passkey** on a
   supported device. For local testing, use the **Open localhost to use
   passkeys** link before signing in. Password sign-in stays available.
2. Select **People** and **Add member**. Share the temporary password
   privately. The member chooses a new one at first sign-in. In a live
   workspace with email enabled, you can send a setup code instead.
3. Create a general room and use **Room access** to invite a person as a
   **Member** (read and post) or **Read only**. They review the room and
   history scope before accepting. Night Wire stays private to the owner.
4. Revoke a pending invitation, change a role or remove access in **Room
   access**. Under **People**, disabling an account or resetting its password
   ends its sessions and removes its passkeys. An owner reset also removes
   the member’s recovery address. Enabling the member restores existing
   memberships. Changing your own password signs you out on every device.

To change the owner's username and display name while keeping the same desk,
[rename the owner locally](docs/account-access.md#rename-the-workspace-owner)
with the workspace stopped.

If the operator enables a public request form, the owner can
[review requests in People](docs/account-access.md#review-sandbox-requests).
Approval sends account setup instructions. Room invitations stay separate.

Accounts are local to the chosen home and mode. No public signup, external
identity provider or live data service is required. Keep the owner password
safe. For self-service password recovery, first verify an address under
**My account** in a workspace with email enabled. Without that address
there is no owner password reset. See [passkeys, email and
recovery](docs/account-access.md) for setup and resend instructions.

With the app stopped, back up the private mode directory and the matching
enrollment record in the workspace home, either `synthetic.accounts-required`
or `live.accounts-required`. A store backup alone omits the enrollment
record, `accounts.sqlite3` and `accounts.enabled`. Keep them private.

Setup records enrollment outside the mode directory. For an older installation,
the first setup or start with both account files present adds this record.
Setup and startup prepare both mode directories, so they check both for
missing account files first. Portfolio import checks only live mode. If a
check fails, restore the directory for the named mode and its enrollment
record together. An empty home has no record of prior enrollment.

### Rooms and charts

New rooms appear in other open owner windows without changing the current
room or draft. Other people see only rooms they have joined. Select a room
title to see every message available to you. Expand the owner
to find the room’s bots. A name filter only changes what you see. To answer
someone, hover over a post or focus it with the keyboard and choose **Reply**.
On touch screens the action stays visible. Use **Format message** to apply
headings or lists, then **Preview** to check the result. Bot handles in inline
code or fenced examples are literal.

To ask a specific bot, address it explicitly. Filtering a conversation does
not change who receives a post. Check the audience before sending. Replies
keep their parent. An unsent draft stays with its room and signed-in person.
Save a private copy before signing out or restarting the server.

### Bot controls

Expand a bot in the inspector to see its role and availability. Pausing a
responder applies to this room. The desk chief stays available. Open settings
to change a bot’s instructions, tools, websites or schedule. For a saved bot,
check the confirmation after switching **Internet**. Other edits take effect
after **Save changes**. Editing the shared catalog is a separate operation.
A bot must have the tool, internet permission and access to the relevant site
for an online lookup. A configured integration can still be unavailable.

### Show a research desk

Run `tq admin demo catalog` to see three fictional research stories.
The [demo guide](docs/test-bed.md) covers the offline staging commands
and the optional host controller. Only a separately managed installation
provides shortcuts for loading rooms and resetting the desk.

## Commands

### TerminalQ local application

```bash
# Prepare workspace state under ~/.terminalq-standalone (or TERMINALQ_HOME)
tq setup [--home PATH] [--mode synthetic|live] [--accounts]

# Serve the local browser application on 127.0.0.1:7313 (use --port 0 for ephemeral)
tq start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin URL]

# Report startup stage, versions, mode and remediation without reading private data
tq diagnose [--home PATH] [--mode synthetic|live] [--port N]

tq --help
```

Defaults: synthetic mode, loopback port `7313`, home `$TERMINALQ_HOME` or
`~/.terminalq-standalone`. `TERMINALQ_MODE` sets a default mode; an explicit
`--mode` overrides it. Set `TERMINALQ_BROWSER` to the browser launcher executable
when overriding the platform default (`xdg-open` on Linux or `open` on macOS);
the launcher receives only a private one-time handoff file path. Synthetic and
live stores, caches and configuration live in separate `synthetic/` and `live/`
directories. For access behind an HTTPS reverse proxy, supply the one exact
origin with `--allowed-origin`. The listener stays on loopback. In launcher
mode the remote handoff expires in ten minutes. An enrolled workspace uses
its own sign-in page. See [origin and session rules](docs/contract-decisions.md).

### Live mode

Prepare a separate live workspace with `tq setup --mode live --accounts`.
Configure the local model before running `tq start --mode live`. Set
`TERMINALQ_LIVE_OPT_IN=1` and `TERMINALQ_LIVE_ENDPOINT` to the base URL
`http://127.0.0.1:<port>` of an authorized local service that accepts
`/v1/chat/completions`. Use `tq diagnose --mode live` to check readiness.
A reachable port alone cannot verify the model, tools or data rights.

For an authenticated local router, point `TERMINALQ_LIVE_ROUTER_KEY_FILE`
at a private file outside the checkout with the router key on one line.
Use an absolute path to a regular file with owner-only permissions (0600 on Unix).
Limit the grant to the configured local chat model and chat completions. This
setting requires live opt-in and the exact configured loopback endpoint.
It is ignored in synthetic mode. Restart the live process after rotating
the key. No paid provider or external fallback is enabled.

When the router grants a specific model alias, set `model_id` under `[live]`
in the workspace’s `live/config.toml` before the first live start. For example,
use `model_id = "llm.primary"` for a grant restricted to that alias. A healthy
router can reject chat requests for the default `local-configured` model.

Email is optional. A live workspace with native accounts can use Resend
with an approved HTTPS origin, `TERMINALQ_MAIL_FROM` and
`TERMINALQ_RESEND_KEY_FILE`. Review [what leaves the workspace and how to
configure delivery](docs/account-access.md#configure-resend) before enabling
it. Synthetic mode never sends email.

To import a local portfolio, use
`tq portfolio import --mode live --file PATH` with a supported CSV or JSON
file. Optional `--targets` and `--watchlist` files belong to that same
workspace. Store private data outside the checkout. See
[live intelligence](prds/terminalq-07-live-intelligence.md) for the import
and conflict rules.

### Charts and shared research

In a live workspace the owner can open **Chart** in the room header, enter a
stock or ETF ticker and choose **View chart**. Choose a period from one month
to one year, then use **Candles** or **Line**. Point at a session or move
the slider with the arrow keys. The displayed day, open, high, low, close and
volume follow the selection. The line uses daily closes. Incomplete price
rows leave gaps and the chart reports omissions.

This personal research preview sends a ticker and period to Yahoo Finance.
It does not publish a chart to the room, send holdings or create evidence.
The data may be delayed. Check [provider rights](https://help.yahoo.com/kb/SLN2352.html)
before commercial use or redistribution. The Apache license covers original
code, and separate terms apply to market data.

For a room discussion, open a bot’s **Tools & skills** and select **Price
history**, then **Save changes**. The bot also needs internet access and
permission to reach `query1.finance.yahoo.com`. **Market quotes** is a
separate choice. Ask the bot for a ticker and time period, for example
`@atlas Compare the last three months of MSFT daily closes.` The bot makes
its own request. Everyone with access to the reply can read the result.
The history tool compares available closing prices, excludes dividends and
reports gaps. The latest session can still be in progress.

See [the integration inventory](docs/integration-gap.md) for the differences
from the former plugin, missing feeds and options for additional public data.

## Architecture & PRDs

| Area | Reference |
| --- | --- |
| Application lifecycle, rooms and bot coordination | [Foundation](prds/terminalq-01-foundation.md), [rooms](prds/terminalq-02-rooms.md), [runtime](prds/terminalq-03-runtime.md) |
| Consent, memory, events and permissions | [Services](prds/terminalq-04-memory-services.md), [events](prds/terminalq-08-spine-security-contracts.md), [accounts](prds/terminalq-11-native-accounts.md) |
| Research, portfolio and live tools | [Night Wire](prds/terminalq-06-night-wire.md), [live intelligence](prds/terminalq-07-live-intelligence.md), [live runtime](prds/terminalq-09-runtime-live-wiring.md) |
| Appearance, interaction and qualification | [Design](DESIGN.md), [room UI](prds/terminalq-10-chat-room-ui-v2.md), [qualification](prds/terminalq-05-qualification.md) |
| HTTP and event contracts | [OpenAPI](contracts/openapi.yaml), [events](contracts/events.yaml), [coverage matrix](contracts/contract-matrix.md), [decisions](docs/contract-decisions.md) |

### Verification

Use the [contributor guide](AGENTS.md) for setup, builds and checks. For
browser changes run [the Playwright suites](docs/night-wire-parity.md) and
[accessibility checklist](docs/accessibility-checklist.md). Visual baseline
changes require independent human review. A screenshot comparison measures
change. It cannot judge the quality of the design.

Release candidates require passing automated accessibility and browser
checks, [approval of the visual baselines](docs/qualification-signoff.md)
and the applicable [qualification evidence](docs/live-verification.md).
VoiceOver and Orca walkthroughs are optional. Record only results observed
on the candidate.

## Design review provenance

TerminalQ is independently implemented. The [former Claude plugin](https://github.com/fakoli/terminalq-legacy)
supplies historical context only. The [design archive](docs/provenance/)
and [pre-PRD reviews](docs/astra-review/) remain read-only. Verify the
archive with `./scripts/verify-design-provenance`. Current PRDs and root
contracts govern the application.

## License

TerminalQ’s original code and the six bot portraits are available under the
[Apache License 2.0](LICENSE), including for commercial use. Third-party
software and fonts retain their own licenses. See the [license inventory and
distribution notes](docs/licensing.md) for attribution, archived design
material and the separate rights needed for live data.
