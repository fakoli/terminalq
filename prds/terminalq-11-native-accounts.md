# Project: TerminalQ — Native accounts and shared room permissions

## Summary

An operator enables local accounts for one workspace. People sign in directly, with no external identity service, shared access code or self-registration. The workspace owner creates and disables accounts. Room owners grant posting or read-only access by invitation. Account creation grants no room, personal data or service access.

## Goals
- A new member can sign in without a code, see only invited rooms, and post only where the owner allows it.

- Give each human a stable identity, a private session and control of their own password.
- Keep existing local startup and remote launcher behavior for workspaces without accounts.
- Make role, scope, consent and withdrawal observable to both people. Keep ordinary work primary and account administration contextual.

## Non-Goals

- Publishing a domain, activating live providers, third-party SSO, public signup, assigning additional workspace owners, affecting existing installs or promoting a release.

## Requirements

- R001: Validate native account input and bound password verification attempts before expensive work. Store salted password hashes using an established implementation. Keep credentials out of URLs, logs, examples, client storage and application snapshots.
- R002: Store account state privately and separately for each data mode. Prevent identity aliasing, owner lockout and stale updates. A disabled or reset account loses prior sessions.
- R003: Make members subject to an explicit surface policy as well as the existing membership, role and history checks. Serving a member must never implicitly grant owner access.
- R004: Integrate local owner setup, sign-in and sign-out, password changes and resets, member management and invitation acceptance with the existing browser and contract. Preserve strict origin checks and opaque HttpOnly SameSite cookies. Keep release sign-off separate.
- R005: Offer optional discoverable WebAuthn passkeys to every active account after initial setup. Show passkey actions only at the configured HTTPS site or, for a local-only workspace, at localhost. Enforce user verification, an exact trusted origin, one-use challenges and the same session and permission checks as passwords. Keep password sign-in available.
- R006: Support optional Resend email for initial setup, password recovery, verification and human room invitations. Bound retries. Preserve invitation identity, history, expiry, role and consent on resend. Keep synthetic testing local.
- R007: Accept a name, email address and reason from an explicitly enabled website for owner review. Create no account, session or message on submission. Only the owner may read the queue, decline without email or approve a member and send account setup to the submitted address. Never grant a room through this flow.

## Risks

- A missing or unreadable account directory after enrollment must fail closed. Never offer launcher access to recover a damaged directory.
- Room history, active sessions and unsent drafts must remain scoped to the person despite sign-out or role changes.

## Decisions

- D001: Account mode is opt-in and independent of the data source. Initial testing uses real accounts with isolated synthetic data. Existing workspaces keep launcher authentication until enrolled locally.
- D002: Keep the single workspace owner. Membership in one room never grants access to another. A viewer may read permitted history and may not post. A member can post in an authorized room. Human sharing requires explicit, identity-bound consent.
- D003: Codex Board authors and independently verifies the separable policy and storage components below. The coordinator owns the cross-component contract, hashing, runtime, CLI, web integration and end-to-end tests. Integration is local pending owner review.
- D004: Mirror Authelia’s device sign-in and short-lived confirmation patterns in the native directory. A passkey is an alternative sign-in method. Email provides confirmation and recovery. Neither changes room authorization. No SSO service, shared identity or passkey migration is required.
- D005: Keep verification codes out of URLs. Only the latest issued code for an account and purpose is usable. Set a password before first sign-in and sign in again after recovery. A personal password change or recovery preserves registered passkeys. Owner resets clear the member’s email and keys. Disabling an account removes its keys. See [account access](../docs/account-access.md) for timing and delivery rules.
- D006: Keep requests in the private directory for at most 30 days of review. Return the same receipt for new, pending and existing addresses while intake is available. A full queue (100 requests) or a server-wide limit of 12 submissions per minute takes precedence. Return the same busy response for all three groups at either limit. Consume a request and create the member together. Retry failed delivery through the existing setup resend action. Allow cross-origin browser access only for the credential-free submission on configured sites.
- D007: Allow the existing owner to change their login and display name together with `tq admin rename-owner` in a local terminal. Require the current owner credentials, explicit home and mode, complete enrollment, exclusive workspace ownership and confirmation. Reserve each former username and advance the owner revision once in the same transaction. Keep principal IDs, member logins, room history and access, passwords, email verification and passkeys intact. Reconcile the public name on startup. This adds no HTTP operation or additional owner.
- D008: Restrict managed test bed resets to the enrolled owner on an explicitly enabled HTTPS live installation. Require a recent identity check, a fresh preview and typed confirmation. Keeping member logins preserves their sign-in methods without retaining rooms. Owner-only mode removes the other accounts. Preserve the owner principal, verified recovery and passkeys, pending access requests and configured live connections. Recheck for intervening writes offline, verify a private backup of persistent data and end sessions on restart. Keep scripted examples separate from browser administration and grant no bot runs or room invitations.

## Features

### F001: Bound native credential input

**Requirements:** R001, R004

### F002: Protect local account records

**Requirements:** R002, R004

### F003: Limit member access

**Requirements:** R003, R004

## Tasks

### T001: Validate account fields and bound sign-in attempts

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/account_policy.rs, scripts/check-account-policy

Implement a small standard-library Rust module with focused inline tests. Expose pub(crate) functions normalize_username(&str) -> Option<String>, valid_display_name(&str) -> bool and valid_password(&str) -> bool. Provide LoginThrottle::default() and allow(&mut self, username: &str, now: std::time::Instant) -> bool. Use no ambient time in tests and do not implement hashing or HTTP.

**Acceptance criteria:**

- When a trimmed 3 to 32 byte username starts with an ASCII letter and contains only ASCII alphanumerics, dash or underscore, then normalize to lower case. Reject other input. Accept already trimmed, nonempty display names up to 80 Unicode scalar values without control characters.
- When a password is checked, then require 15 through 128 Unicode scalar values, at least one non-whitespace character and no controls. Preserve the supplied value exactly, allow spaces and avoid composition rules.
- When sign-in attempts arrive, then admit at most 10 per canonical username and at most 120 overall in a rolling 60 second window. Do not retain rejected input, grow unbounded, evict live attempts or extend lockout on denial. Exercise the exact time boundary. Provide a standalone sh check script that compiles and runs the inline tests in a temporary directory and cleans up.

**Verification:**

- `sh scripts/check-account-policy` (covers 1, 2, 3)

### T002: Constrain the private SQLite account directory

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/accounts.sql, crates/terminalq-api/tests/account_directory.py

Author the initial private SQLite schema and exercise the actual DDL with Python standard-library sqlite3 and unittest. Use a single STRICT table accounts, no fixture credentials. Columns are principal_id TEXT PRIMARY KEY, username TEXT, display_name TEXT, password_phc TEXT, enabled INTEGER DEFAULT 1, must_change INTEGER DEFAULT 0 and revision INTEGER DEFAULT 1. All are NOT NULL. Use the existing owner principal prn_owner_human, never a client-selectable role column. The coordinator binds SQLx, hashes and private filesystem handling.

**Acceptance criteria:**

- When an owner or member is inserted, then enforce unique lower-case account names with the same 3-32 ASCII grammar, unique stable principal IDs (owner or prn_user_ followed by exactly 32 lowercase hex digits), trimmed nonempty display name up to 80 characters, nonempty password hash, boolean flags and positive revision.
- When an account changes, then principal IDs are immutable and only the offline owner transition in D007 can change a username, revision advances exactly once and the owner can never be disabled, deleted, or assigned a temporary password. Explicitly test invalid inserts, stale writes, owner preservation and normal enable, disable and password-change updates. The test must resolve the schema path relative to the test file.

**Verification:**

- `python3 crates/terminalq-api/tests/account_directory.py` (covers 1, 2)

### T003: Enforce the workspace member surface

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/member_access.rs, scripts/check-member-access

Implement a small standard-library Rust policy module with inline tests. Expose pub(crate) fn member_route_allowed(method: &str, path: &str) -> bool for a method and canonical URI path without query. This only narrows an authenticated workspace member's API surface. Observing this allowlist never replaces actual membership, history or room role checks in handlers.

**Acceptance criteria:**

- When a workspace member uses GET, then allow exactly /api/v1/session, /api/v1/session/security, /api/v1/invitations, /api/v1/invitations/{invitation_id}, /api/v1/rooms, /api/v1/rooms/{room_id}, /api/v1/rooms/{room_id}/members and /api/v1/rooms/{room_id}/messages.
- When a member uses POST, allow /api/v1/session/logout, /api/v1/session/password, /api/v1/invitations/{invitation_id}/accept, /api/v1/rooms/{room_id}/messages and /api/v1/rooms/{room_id}/messages/preview. Under /api/v1/session/ also allow only their own passkeys/{register,confirm,remove}, email/{start,confirm,remove} and elevation/{start,confirm}. No other authenticated methods, paths, empty or malformed segments, encoded separators, admin endpoints, snapshots, privacy data, tools or financial routes are permitted.
- When a path contains an identifier, then accept a single safe ASCII identifier segment matching room_[a-z0-9][a-z0-9_.-]* for room IDs and inv_[a-z0-9][a-z0-9_.-]* for invitation IDs, anchored at both ends. Reject path aliases. Cover the positive and negative cases. Provide a standalone sh check script that compiles and runs the inline tests in a temporary directory and cleans up.

**Verification:**

- `sh scripts/check-member-access` (covers 1, 2, 3)

## Integration acceptance

Use `./scripts/test-e2e e2e/native-accounts.spec.ts` to verify site-specific guidance, passkey registration, cancellation, sign-in across restart, removal and password fallback. Use `./scripts/test-e2e --account-email` to verify the website form, owner review, account-only approval, the local inbox, setup, cross-browser reset, confirmation, resend and human invitation scope. No external email, physical device or live service is implied.

Use separate browser contexts with a fresh private workspace. Verify local-only enrollment, invalid sign-in, sign-out, password rotation, account disable and re-enable, invitation scope and revocation, member posting, viewer denial, no owner data for a new member, restart and the unchanged launcher. Verify contracts, Rust, browser type checks, accessibility, keyboard, reflow and approved baselines. Account acceptance is separate from [release qualification](../docs/qualification-signoff.md).
