# Passkeys, email and recovery

TerminalQ keeps accounts, sessions and room permissions in the workspace.
The owner enrolls locally with [workspace accounts](../README.md#workspace-accounts).
Anyone with an active account can choose a passkey, including a member with
read-only room access. Password sign-in stays available. Workspaces using the
one-time launcher keep that sign-in flow.

## Sign in with a passkey

1. Sign in with your password at the workspace’s HTTPS address. For a local
   workspace without a public origin, use **Open localhost to use passkeys**
   on the sign-in page. If the owner configured an HTTPS address, only that
   address can register or use passkeys. Keep the same hostname when you return.
2. Open your initials, then **My account** and **Add passkey**. Confirm
   your identity, name the device and follow the browser prompt.
3. Sign out and choose **Sign in with a passkey**. Your device or password
   manager lets you pick the account. Cancel to use your password instead.

Each account can have eight passkeys. Review names, sites and dates under
**My account**. Removing one ends other sessions for this account. Remove
the saved entry from your device or password manager separately if needed.
A different site needs a new registration. An authenticator must support
discoverable credentials and user verification.

## Rename the workspace owner

Stop the workspace and back up the entire private home, including its
enrollment record. A server restart signs everyone out. Save drafts first.

```sh
tq admin rename-owner --home ~/.tq-preview --mode synthetic
```

Use your existing home and specify `live` for a live workspace. In a local
terminal, enter the current owner username, a new username, a display name
and the current password. Type `RENAME` to confirm. An existing or retired
username is unavailable. Canceling leaves the account unchanged.

Start the workspace again. Use the new username with the same password.
The same person still owns the private desk, rooms and history. Members,
invitations, recovery email and registered passkeys stay in place. A device
may still show the label it saved at registration. Historical messages
keep their original text.

In a workspace with email enabled, use the new username for password
recovery. To add an address, open **My account** and choose **Add email**.
Confirm it in the browser that requested the code.

The old login stays reserved in the private account directory. There is no
alias or second administrator. This command cannot reset a password or
verify an email address.

## Reset an enrolled test bed

An owner on an explicitly managed test installation can open **My account →
Preview reset**. Review the counts before choosing whether to keep member
logins. Existing room access ends in both cases. See [reset options and
backup limits](test-bed.md#reset-a-managed-test-bed).

## Review sandbox requests

Visitors choose **Request access** on the [TerminalQ site](https://terminalq.ai/request-access/).
The form asks for a name, an email address and what the visitor wants to try.
Leave out private research, financial data and account details. A receipt
means the form reached TerminalQ. It gives no access and sends no email.

1. As the workspace owner, open your initials, then **People** and
   **Access requests**. Choose **Review** beside the person. The name and
   reason come from the visitor. The email address is still unverified.
2. Check the address, display name and suggested username. Edit the name
   or username if needed. **Approve and invite** creates one member and
   asks Resend to send the setup code to the original address. If TerminalQ
   can’t confirm delivery, ask the member to check their inbox before using
   **Resend setup email** beside that member. Only the newest code works.
3. To remove a request instead, choose **Decline**, then **Decline request**.
   This sends no message. Escape, **Back** and **Cancel** return to the
   review with both edits intact.
4. Members set a password and sign in before they can use their accounts.
   Give them access to a shared room separately under **Room access**.
   The owner’s private desk stays private.

Only the owner sees pending requests. TerminalQ stores them in the private
account directory, outside room history. It ignores repeat submissions for
the same address while a request is pending or an account has that address.
A repeated submission cannot edit a request or extend its lifetime. Approval
and decline remove the request. After 30 days a request can no longer be
approved. Startup, new submissions and queue reads clear expired entries.
Protect backups of this directory like other private account records.

## Set up an account or reset a password

| Goal | Where to start | What happens |
| --- | --- | --- |
| Add a member | Owner → **People** → **Add member** | Choose a temporary password or, when available, **Email a setup code**. No room access is granted. |
| Finish setup | **Set up account** | Enter the username, the newest code and a new password. Sign in separately. The address becomes verified. |
| Verify an existing account’s email | **My account** → **Add email** | Confirm the current password, then enter the code sent to the new address. Owners can enable their own recovery this way. |
| Recover a password | **Forgot password?** | Enter the username. Choose **Send code**, or **I have a code** on another device. Set a new password and sign in again. Existing sessions end. Registered passkeys still work. |
| Share a room | Owner → **Room access** → **Invite** | A verified recipient also gets a notification when email is enabled. They sign in, review the role and history and decide whether to join. |
| Resend | **Resend setup email**, **Resend code** or **Resend invitation** | Setup and recovery use only the latest issued code. An invitation reminder keeps the same invitation, role, history and expiry. It cannot restore revoked access. |

A verified address is private to the account. The owner can see whether
setup is pending and whether a notification can be sent. If an address was
entered incorrectly, the owner can use **Reset password** and share a
temporary password privately. That action clears the member’s previous
passkeys and email and ends all sessions. Disabling a member ends sessions
and removes passkeys. Room memberships remain. Enabling the member lets
them sign in again or finish a pending setup.

Keep the owner password safe. Recovery by email requires an enabled sender
and a verified address. With email off, members can ask the owner for a
temporary password. There is no administrative reset for the owner.

### Codes and confirmation

- Setup and password recovery codes last one hour. A password reset never
  signs you in automatically. The public response is the same for known
  and unknown usernames.
- Changing a verified address or managing passkeys with email enabled
  requires confirmation through your current verified address. Address
  verification and identity codes last five minutes. A confirmation applies
  to that session for ten minutes. Each device confirms separately.
  Without an active, verified inbox
  TerminalQ checks your current password.
- Enter codes in the app. They do not appear in links. Five incorrect
  attempts, successful use, replacement or server restart invalidate a
  code. Request another if needed.
- Allow at least one minute between requests for the same purpose. The
  workspace also limits delivery attempts to eight per account or recipient
  and 100 overall in a rolling hour. These counters are in memory. If a
  send fails, retry the saved account or invitation. A provider may accept
  a request before a timeout. Check the inbox first.

## Configure Resend

Email is off by default. It requires a [live workspace](../README.md#live-mode)
with native accounts, live opt-in and one authorized HTTPS origin. Synthetic
startup ignores mail configuration. The operator supplies both settings
to the live process and restarts it after changes.

| Setting | Value |
| --- | --- |
| `TERMINALQ_ALLOWED_ORIGIN` or `--allowed-origin` | The exact public HTTPS origin, with no path. TerminalQ uses this address in the email and for passkeys. |
| `TERMINALQ_MAIL_FROM` | A single plain sender address on a verified domain. Omit display names. |
| `TERMINALQ_RESEND_KEY_FILE` | Absolute path outside the checkout to a private regular file containing one [Resend sending key](https://resend.com/docs/dashboard/api-keys/permissions) restricted to the sending domain. On Unix use mode 0600 and no links. |

To accept requests, also set `TERMINALQ_ACCESS_REQUEST_ORIGINS` to one
through four distinct HTTPS website origins separated by commas. Use exact,
lowercase origins without spaces, paths, wildcards or a trailing slash.
Keep the workspace origin separate.

Omit the setting to leave the public route unmounted, even with email enabled.
The workspace grants no cross-origin access. Website preflights and submissions
receive 403. An anonymous submission from the workspace itself receives 401.

When enabled, only the anonymous JSON submission accepts the configured
website origins. It rejects cookies and authentication headers. The owner
reviews requests in the signed-in workspace. A 503 means configured intake
is temporarily unavailable. The queue holds 100 requests and the server
admits up to 12 submissions per minute across all visitors. At either limit
everyone receives 503, including people with a pending request or an
existing account.

TerminalQ trims whitespace and U+FEFF at the ends of names and reasons.
If an older submission has nothing left in either field, People marks it
as missing. You can still review the address and decline the request.
To approve, enter a display name and a username. New requests always
require both a name and a reason.

Omit the request origins and both mail settings to turn delivery off. An incomplete pair, an
invalid sender, a missing origin or an unreadable key stops startup in an
opted-in live account workspace. A local configuration check cannot prove
that the provider accepts the key or delivers the message.

The server uses the [Resend email API](https://resend.com/docs/api-reference/emails/send-email)
at `https://api.resend.com/emails` over HTTPS. Each message contains a sender,
one recipient, a subject and plain text. Account emails include the workspace
address, username and single-use code. Room notifications contain the
workspace address and instructions only. The recipient reviews room names,
messages, roles and history inside TerminalQ. No passwords, device proofs,
portfolio data or room content go to the mail provider.

The design follows Authelia’s [passkey settings](https://www.authelia.com/configuration/second-factor/webauthn/)
and [short-lived identity confirmation](https://www.authelia.com/configuration/identity-validation/elevated-session/).
TerminalQ owns its account directory and uses the browser’s WebAuthn API.
This adds no external login dependency or mandatory second factor.

## Verify locally

Run `./scripts/test-e2e` for the full suite or
`./scripts/test-e2e --account-email` for the email flow only. The latter
uses a disposable synthetic store, a private in-memory inbox compiled only
for tests and a Chromium virtual authenticator. For Firefox’s native account,
email and password journeys, run `./scripts/test-e2e --account-firefox`.
Firefox skips the Chromium virtual authenticator test. Both browsers wait
for the idle desk and check the Mandate, Portfolio and Sources regions
before the desktop and phone accessibility scans. The owner continues from
People to room creation without reloading. The threaded reply test checks
that the same owner session survives a reload.

The email tests serve the marketing page and workspace on separate loopback
origins. They check that a second submission preserves the first, a canceled
decline keeps edits, a confirmed decline sends nothing, and an approved member
starts without a shared room. A second owner window checks that focus
stays in People when another window removes a request. The member cannot
read or manage the queue.

Allow just over a minute for the real resend cooldown. The test passes
codes over a private pipe and never opens an external mailbox. These
checks do not qualify physical authenticators, live delivery or the
public origin. See
[live verification](live-verification.md) before testing any of those.
