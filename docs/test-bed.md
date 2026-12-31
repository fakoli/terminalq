# Show a research desk

Run this with the TerminalQ CLI to read the three fictional scenarios.

```sh
tq admin demo catalog
```

The catalog opens no workspace. The standalone CLI builds disposable
copies. It does not publish rooms, restart a service or reset an active desk.

## Preview a managed desk

The commands `terminalq-demo` and `terminalq-reset` below belong to a
**separately installed host controller**. They do not ship with `tq`.
Use them on the host of a managed installation that provides both commands.
If you have only the standalone CLI, see [offline staging](#offline-staging).

Run `terminalq-demo` without arguments to see which stories are already
present. This preview adds no rooms, signs nobody out and sends no messages.

## Give a two-minute tour

1. Run `terminalq-demo load brief`. Check the site and room in the preview.
   Save any work before typing **LOAD**. Everyone signs in again after the restart.
2. Open **Demo · Morning brief** in the room list. Explain that the examples
   use fictional figures and scripted replies. Ask what the price move tells us.
3. Read Ledger’s reply to Mara. The price rose at 08:35, seven minutes before
   the port announced its shortlist. Ask whether anyone has seen an award.
4. Return to the room and show Atlas’s summary. Ask the audience what
   document would settle the question.
5. After the tour, run `terminalq-demo clean brief` and type **CLEAN**.
   Pressing Enter at any confirmation cancels the operation.

| Command | What to show |
| --- | --- |
| `terminalq-demo load brief` | North Pier rises from $40 to $42. Use the timestamps to distinguish a shortlist from a contract award. |
| `terminalq-demo load earnings` | Briar Works posts higher profit while cash from operations falls. Follow the unpaid invoice through Quill’s and Vigil’s notes. |
| `terminalq-demo load risk` | Two positions depend on one ferry. Trace a hypothetical disruption from the individual holdings to the whole portfolio. |
| `terminalq-demo load all` | Load all missing stories for one presentation. Existing stories stay in place. |
| `terminalq-demo clean all` | Remove intact demo rooms together. A protected room stops publication for that selection. Clean individual untouched stories instead. |

Show the private room from the owner’s screen. Each room has four scripted
posts, including a threaded counterpoint. The scripted authors are read-only.
Marking posts as read does not affect cleanup. Demo loading gives no one
else access, invites nobody and calls no model, data provider, mail service or trading
service. Figures live only in the sample messages. There are no simulated
trades, imported holdings or invented evidence links in personal research.

Demo rooms use the normal 24-hour temporary room policy. Saving a draft,
posting, inviting someone, pinning a message or editing the room can block
early cleanup. **Expiry still applies.** Save anything worth keeping in a
permanent room before then.
A room title alone never authorizes removal. If a story has already expired,
let the normal purge finish before loading it again.

## Reset a managed test bed

On the managed host, run `terminalq-reset` for a preview. In the app, the
owner can instead open **My account → Preview reset**. Review the
counts first. This clears the desk for everyone, including rooms, messages,
invitations, saved drafts, research, memories and customized bots. Each reset
starts with Private Desk and General Assistant, one of six starter bots.

| Choice | Command |
| --- | --- |
| Keep member logins, with no previous room access | `terminalq-reset desk` |
| Keep only the owner and remove all member accounts | `terminalq-reset owner` |
| Check the last operation on the host | `terminalq-reset status` |

Both choices keep the owner’s identity, sign-in methods, configured live
connections and pending access requests. The browser checks your current
password or verifies your identity by email. Type **RESET** only after
checking whose accounts will remain. The host saves a verified private
backup of persistent data before replacement. Temporary rooms are excluded.
Everyone is signed out. Members who keep their logins need new room
invitations. Check the new desk before trying a second time.

## Operator boundary

The optional browser control requires enrolled native accounts, live mode,
live opt-in, an explicit HTTPS origin and `TERMINALQ_TEST_BED=1` on Unix.
The owner alone receives `test_bed: true` in their sign-in settings.
The local controller uses a private Unix socket at `test-bed.sock` in the
workspace home. No credentials pass through that socket.

| Endpoint | Behavior |
| --- | --- |
| `GET /api/v1/accounts/test-bed` | Returns counts, a busy flag and a short-lived revision for one preview. |
| `POST /api/v1/accounts/test-bed` | Checks the owner, confirmation, scope and revision. A 202 accepts a request. A 409 calls for a fresh preview. |

## Offline staging

Only the operator loads or cleans examples. The standalone CLI accepts
`load` and `clean` for `brief`, `earnings`, `risk` or `all`. For example,
use **one** of the following on a fresh stage.

```sh
tq admin demo load brief --stage /absolute/path/to/private-copy
tq admin demo clean all --stage /absolute/path/to/private-copy
```

The stage must be a private directory containing only an offline
`desk.sqlite3` copy and its matching `demo-rooms.json` registry if one
exists. Never point it at a workspace. Use regular files, owner access
only and no links. Keep the registry and database together.

Cleanup checks every selected room before removing any. A failure during
staging can still leave a partial copy. **Discard the entire failed stage.**
The managed host publishes only a successful, complete stage after checking
that the stopped desk still matches the preview. The host controller owns
the confirmation, offline verification, restart, rollback and recovery.
