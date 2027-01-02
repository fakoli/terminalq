# Contract Traceability Matrix

This document records both the active candidate-scoped gate matrix enforced by
`./scripts/check-traceability` (against `contracts/traceability-scope.yaml`) and
the foundation shipping capability matrix for `prds/terminalq-01-foundation.md`.
Predecessor contract-matrix obligations and their `retained`, `revised`, or
`retired` dispositions under `/api/v1` are recorded in
[`docs/contract-decisions.md`](../docs/contract-decisions.md).

## Candidate-Scoped Gate Matrix

The table below is validated directly by `./scripts/check-traceability` against
`contracts/traceability-scope.yaml`.

| Requirement | PRD | Acceptance criterion | Contract reference | Fixture scenario | Executable test |
|---|---|---|---|---|---|
| R001 | terminalq-05-qualification | T518:1; T518:3 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-contract-validation | contracts/tests/test_contract_tools.py::test_t518_contract_primary_scenario; contracts/tests/test_contract_tools.py::test_t518_contract_rejection_evidence; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_accepts_valid_contract_and_mapped_example; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_invalid_openapi_and_names_discrepancy |
| R001 | terminalq-05-qualification | T518:1; T518:3 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-unvalidated-example | contracts/tests/test_contract_tools.py::test_t518_unvalidated_example_rejection_evidence; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_accepts_valid_contract_and_mapped_example; contracts/tests/test_contract_tools.py::ContractValidatorTests::test_rejects_example_file_the_validator_would_otherwise_ignore |
| R004 | terminalq-05-qualification | T518:2 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-traceability | contracts/tests/test_contract_tools.py::test_t518_traceability_primary_scenario; contracts/tests/test_contract_tools.py::test_t518_traceability_rejection_evidence; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_accepts_resolved_requirement_mapping; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_and_names_every_unresolved_reference |
| R004 | terminalq-05-qualification | T518:2 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-traceability-missing-prd | contracts/tests/test_contract_tools.py::test_t518_missing_prd_rejection_evidence; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_accepts_resolved_requirement_mapping; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_unknown_prd_mapping_by_qualified_id |
| R004 | terminalq-05-qualification | T518:2 | invariant:prds/terminalq-05-qualification.md#t518-author-contract-validation-and-traceability-gate-scripts | scenarios/contract-gates-t518.json#t518-traceability-missing-requirement | contracts/tests/test_contract_tools.py::test_t518_missing_requirement_rejection_evidence; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_accepts_resolved_requirement_mapping; contracts/tests/test_contract_tools.py::TraceabilityGateTests::test_rejects_missing_requirement_mapping_by_qualified_id |

## Foundation Shipping Capability Matrix (`terminalq-01-foundation`)

Every shipping capability in `prds/terminalq-01-foundation.md` (`R001`–`R016`)
maps to a versioned `/api/v1` contract operation or `terminalq-sse-v1` event,
a representative fixture, an automated verification target, and an acceptance
outcome.

| Capability | Requirements | Contract operation / event | Representative fixture | Automated verification | Acceptance outcome |
|---|---|---|---|---|---|
| Clean-checkout local readiness & mode reporting | R001, R002, R003, R005 | `operation:healthGet` (`GET /api/v1/health`) | `contracts/examples/health.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-cli --test cli_tdd`; `cargo test --locked -p terminalq-cli --test mode_isolation_tdd`; `cargo test --locked -p terminalq-api --test health_tdd` | Clean checkout launches on `127.0.0.1` in synthetic mode by default; health, diagnostics, and chrome agree on mode without reading the synthetic store in live mode. |
| One-time bootstrap session handshake & host/origin guard | R002, R005, R006 | `operation:sessionBootstrap` (`POST /api/v1/session/bootstrap`); `operation:sessionCurrent` (`GET /api/v1/session`) | `contracts/examples/session.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test auth_bootstrap_tdd` | One-time bootstrap secret exchanges for an `HttpOnly, SameSite=Strict, Path=/api/v1` `tq_session` cookie; secret reuse, missing cookies, and disallowed host/origin requests fail closed without leaking credentials. |
| Authorized room discovery & ownership boundaries | R005, R006 | `operation:roomsList` (`GET /api/v1/rooms`), `operation:roomListEvents` (`GET /api/v1/room-list/events`) | `contracts/examples/rooms.json` | `./scripts/validate-contracts`; ownership/authorization boundaries: `cargo test --locked -p terminalq-domain --test authorization_tdd`, `cargo test --locked -p terminalq-api --test submission_tdd`, `cargo test --locked -p terminalq-api --test preferences_tdd`; planned: mount and endpoint tests for `GET /api/v1/rooms` (`roomsList` room summaries and `last_selected` marker) | Authenticated principal sees only authorized room summaries with server-computed counts and `last_selected` marker; other principals' rooms remain inaccessible. |
| Authoritative room snapshot, structured artifacts & Night Wire profile | R004, R005, R006, R008, R013, R014 | `operation:roomSnapshotGet` (`GET /api/v1/rooms/{room_id}/snapshot`) | `contracts/examples/room-snapshot.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test submission_tdd`; `cargo test --locked -p terminalq-store --test schema_tdd`; `cargo test --locked -p terminalq-runtime --test night_wire_tdd` | Snapshot returns authorized participants, ordered contributions, structured Night Wire artifacts (`briefing`, `mandate`, `book`, `ledger`, `verdict`, `watchlist`), evidence, server-computed counts, and a consistent `watermark.event_seq`; UI renders server values verbatim without client-side domain math. |
| Scripted demonstration submission, idempotency & revision guards | R004, R005, R008, R009, R013 | `operation:roomSubmissionCreate` (`POST /api/v1/rooms/{room_id}/submissions`) | `contracts/examples/submission.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test submission_tdd`; `cargo test --locked -p terminalq-store --test atomic_mutations_tdd`; `cargo test --locked -p terminalq-runtime --test synthetic_determinism_tdd` | Identical retries with the same principal-scoped `idempotency_key` return the original result; conflicting key reuse or stale `expected_revision` fails with `409`; unsupported synthetic prompts return an honest `scope_explanation`; state, revision, and events commit atomically. |
| Per-user navigation preferences & authorized reopen | R005, R006, R007, R009 | `operation:preferencesGet` (`GET /api/v1/preferences`); `operation:preferencesUpdate` (`PUT /api/v1/preferences`) | `contracts/examples/preferences.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test preferences_tdd`; `npm --prefix apps/web test` | Reopening after restart restores the user's last authorized room and saved briefing without regenerating it; revoked or unavailable rooms return `last_selected_status: unavailable` with a safe notice and no private content; stale updates fail with `409 stale_revision`. |
| Room-scoped ordered SSE delivery, heartbeats, replay & reset convergence | R004, R005, R009, R010 | `operation:roomEventsStream` (`GET /api/v1/rooms/{room_id}/events`); `event:submission.filing`; `event:contribution.created`; `event:artifact.published`; `heartbeat`; `reset` | `contracts/examples/events.stream.txt`; `contracts/examples/room-snapshot.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test sse_tdd`; `npm --prefix apps/web test` | Subscribers receive strictly ordered, room-scoped committed events with `id: <room_seq>`, UTC timestamps, `<= 15s` heartbeats, `Last-Event-ID` replay (`>= 24h` / `10,000` events), bounded queues (`64`) that never block writers, and `reset` or polling fallback converging on `roomSnapshotGet` without duplicate visible content. |
| RFC 9457 safe problem details & non-echoing validation errors | R005, R011 | `ValidationProblem` (`400`), `UnauthorizedProblem` / `BootstrapUnauthorizedProblem` (`401`), `ForbiddenProblem` (`403`), `NotFoundProblem` (`404`), `SubmissionConflictProblem` / `StaleRevisionConflictProblem` (`409`), `InternalProblem` (`500`), `UnavailableProblem` (`503`) | `contracts/examples/problem.json` | `./scripts/validate-contracts`; `cargo test --locked -p terminalq-api --test auth_bootstrap_tdd`; `cargo test --locked -p terminalq-api --test submission_tdd`; planned under `T107`: `cargo test --locked -p terminalq-api --test problem_details_tdd` and browser problem-error tests | Every failed HTTP request returns `application/problem+json` with matching HTTP status, stable machine-readable `code`, safe explanatory text, and field-level `errors` on validation failures without echoing sensitive input; browser preserves pending input on conflict. |
| Night Wire shell first paint, state recovery, accessibility & responsive reflow | R012, R014, R015 | `operation:healthGet`; `operation:roomSnapshotGet`; `operation:roomEventsStream`; `operation:preferencesGet` | `contracts/examples/room-snapshot.json`; `contracts/examples/problem.json`; `contracts/examples/events.stream.txt` | `npm --prefix apps/web run typecheck`; `npm --prefix apps/web test`; planned qualification checks: Playwright desktop/mobile & WCAG 2.2 AA verification | Editorial shell paints with accessible placeholders independently of data readiness; empty, populated, interrupted, unavailable, and partial-panel states stay distinct; roster filtering is presentation-only; keyboard navigation, focus preservation, reduced motion, and `320px`–`1440px` reflow pass. |
| Contract validation, additive v1 compatibility, generated types & traceability gate | R005, R016 | `contracts/openapi.yaml`; `contracts/events.yaml`; `contracts/v1-baseline.json`; `contracts/contract-matrix.md`; `docs/contract-decisions.md` | All `contracts/examples/*.json` and `contracts/examples/events.stream.txt` | `./scripts/validate-contracts`; `./scripts/check-traceability`; `./scripts/test-contract-tools`; `npm --prefix apps/web run typecheck`; planned under `T106`: `.github/workflows/ci.yml` contract & generated-type drift gates | Local gates reject invalid OpenAPI/SSE specs, unvalidated or malformed fixtures, breaking v1 baseline changes, and missing traceability links; `T106` wires contract and generated-type drift checks into CI. |

## Native accounts (`terminalq-11-native-accounts`)

The account scope is additive to the T518 gate. Use an isolated synthetic home.
Only response fixtures are stored. Tests create credential inputs in memory.

| Scope | Requirements | Executable evidence |
|---|---|---|
| Username, passphrase bounds and rolling limits | R001 | `sh scripts/check-account-policy` |
| Directory, identity, uniqueness and owner guards | R002 | `python3 crates/terminalq-api/tests/account_directory.py` |
| Member route policy | R003 | `sh scripts/check-member-access` |
| Local setup, sessions, owner actions, member consent, restricted history, posting and revocation | R001–R004 | `./scripts/test-e2e e2e/native-accounts.spec.ts` |
| User-verified passkeys, site-specific sign-in controls, cancellation, origin checks, restart and removal | R005 | `cargo test --locked -p terminalq-api --lib accounts::passkeys`, `./scripts/test-e2e e2e/native-accounts.spec.ts` |
| Single-use setup and recovery, verification, invitation reminders and the offline Resend request | R006 | `cargo test --locked -p terminalq-api --lib accounts::mail`, `./scripts/test-e2e --account-email` |
| Existing unenrolled launcher | R004 | `./scripts/test-e2e e2e/synthetic-journeys.spec.ts` |

## Contract Operation and Event Coverage Index

The index covers all 108 HTTP operations, 26 durable room events, two room
control frames and the separate owner notification `room.created`. The notification
carries only `{}` and prompts a fresh authorized list read. It has no room cursor.

`crates/terminalq-api/tests/bot_extensions_routes_tdd.rs` exercises the catalog
and bot settings with authenticated HTTP requests. A catalog entry describes
what can be selected. Network and room authorization still apply at execution.
Schema-only rows identify operations without a dedicated golden response.

| Surface | Identifier | Golden fixture / validation status |
|---|---|---|
| OpenAPI operation | `healthGet` (`GET /api/v1/health`) | `contracts/examples/health.json` |
| OpenAPI operation | `diagnosticsGet` (`GET /api/v1/diagnostics`) | `contracts/examples/health.json` (`Health`, authenticated) |
| OpenAPI operation | `modeGet` (`GET /api/v1/mode`) | `contracts/examples/mode-status.json` (`ModeStatus`, authenticated) |
| OpenAPI operation | `sessionBootstrap` (`POST /api/v1/session/bootstrap`) | `contracts/examples/session.json` |
| OpenAPI operation | `sessionLogin` (`POST /api/v1/session/login`) | `contracts/examples/session.json`, `contracts/examples/change-required.json` |
| OpenAPI operation | `sessionOptions` (`GET /api/v1/session/options`) | `contracts/examples/sign-in-options.json` |
| OpenAPI operation | `sessionPasskeyStart` (`POST /api/v1/session/passkey/start`) | Schema-validated `PasskeyChallenge` in the native browser passkey test |
| OpenAPI operation | `sessionPasskeyFinish` (`POST /api/v1/session/passkey/finish`) | `contracts/examples/session.json` |
| OpenAPI operation | `sessionRecoveryRequest` (`POST /api/v1/session/recovery/request`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `sessionRecoveryComplete` (`POST /api/v1/session/recovery/complete`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `sessionSecurity` (`GET /api/v1/session/security`) | `contracts/examples/account-security.json` |
| OpenAPI operation | `passkeyRegister` (`POST /api/v1/session/passkeys/register`) | Schema-validated `PasskeyCreation` in the native browser passkey test |
| OpenAPI operation | `passkeyConfirm` (`POST /api/v1/session/passkeys/confirm`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `passkeyRemove` (`POST /api/v1/session/passkeys/remove`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `elevationStart` (`POST /api/v1/session/elevation/start`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `emailStart` (`POST /api/v1/session/email/start`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `elevationConfirm` (`POST /api/v1/session/elevation/confirm`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `emailConfirm` (`POST /api/v1/session/email/confirm`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `emailRemove` (`POST /api/v1/session/email/remove`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `testBedPreview` (`GET /api/v1/accounts/test-bed`) | `contracts/examples/test-bed-preview.json` |
| OpenAPI operation | `testBedReset` (`POST /api/v1/accounts/test-bed`) | `contracts/examples/test-bed-reset.json`, `contracts/examples/account-action.json` |
| OpenAPI operation | `accessRequest` (`POST /api/v1/access-requests`) | `contracts/examples/access-request.json`, `contracts/examples/account-action.json` |
| OpenAPI operation | `accessRequestList` (`GET /api/v1/accounts/requests`) | `contracts/examples/access-requests.json` |
| OpenAPI operation | `accessRequestApprove` (`POST /api/v1/accounts/requests/approve`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `accessRequestDecline` (`POST /api/v1/accounts/requests/decline`) | `contracts/examples/account-action.json` |
| OpenAPI operation | `accountMail` (`GET /api/v1/accounts/mail`) | `contracts/examples/account-mail.json` |
| OpenAPI operation | `accountInvite` (`POST /api/v1/accounts/invite`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `accountResend` (`POST /api/v1/accounts/resend`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `invitationEmail` (`POST /api/v1/invitations/email`) | `contracts/examples/mail-delivery.json` |
| OpenAPI operation | `sessionLogout` (`POST /api/v1/session/logout`) | `contracts/examples/signed-out.json` |
| OpenAPI operation | `sessionChangePassword` (`POST /api/v1/session/password`) | `contracts/examples/signed-out.json` |
| OpenAPI operation | `accountsList` (`GET /api/v1/accounts`) | `contracts/examples/accounts.json` |
| OpenAPI operation | `accountCreate` (`POST /api/v1/accounts`) | Schema-validated `Account`, directory entry in `contracts/examples/accounts.json` |
| OpenAPI operation | `accountUpdate` (`PATCH /api/v1/accounts/{principal_id}`) | Schema-validated `Account`, directory entry in `contracts/examples/accounts.json` |
| OpenAPI operation | `invitationInbox` (`GET /api/v1/invitations`) | `contracts/examples/invitation-inbox.json` |
| OpenAPI operation | `sessionCurrent` (`GET /api/v1/session`) | `contracts/examples/session.json` |
| OpenAPI operation | `roomListEvents` (`GET /api/v1/room-list/events`) | `contracts/examples/room-list-invalidation.json` |
| OpenAPI operation | `roomsList` (`GET /api/v1/rooms`) | `contracts/examples/rooms.json` |
| OpenAPI operation | `roomsCreate` (`POST /api/v1/rooms`) | `contracts/examples/room-detail.json` (`RoomDetail`) |
| OpenAPI operation | `roomGet` (`GET /api/v1/rooms/{room_id}`) | `contracts/examples/room-detail.json` (`RoomDetail`) |
| OpenAPI operation | `roomUpdate` (`PATCH /api/v1/rooms/{room_id}`) | `contracts/examples/room-detail.json` (`RoomDetail`) |
| OpenAPI operation | `roomArchive` (`POST /api/v1/rooms/{room_id}/archive`) | Schema-validated in `contracts/openapi.yaml` (`RoomLifecycleResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomRenew` (`POST /api/v1/rooms/{room_id}/renew`) | `contracts/examples/room-detail.json` (`RoomDetail` response schema shape; no temporary-renew state fixture yet) |
| OpenAPI operation | `roomPromote` (`POST /api/v1/rooms/{room_id}/promote`) | `contracts/examples/room-detail.json` (`RoomDetail`) |
| OpenAPI operation | `roomTombstoneGet` (`GET /api/v1/rooms/{room_id}/tombstone`) | Schema-validated in `contracts/openapi.yaml` (`RoomTombstone`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomSnapshotGet` (`GET /api/v1/rooms/{room_id}/snapshot`) | `contracts/examples/room-snapshot.json`; `contracts/examples/night-wire-snapshot.json` |
| OpenAPI operation | `roomMandateUpdate` (`PATCH /api/v1/rooms/{room_id}/mandate`) | `contracts/examples/mandate-update.json` |
| OpenAPI operation | `roomSubmissionCreate` (`POST /api/v1/rooms/{room_id}/submissions`) | `contracts/examples/submission.json` |
| OpenAPI operation | `roomEventsStream` (`GET /api/v1/rooms/{room_id}/events`) | `contracts/examples/events.stream.txt` |
| OpenAPI operation | `roomMembersList` (`GET /api/v1/rooms/{room_id}/members`) | Schema-validated in `contracts/openapi.yaml` (`RoomMemberList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomMemberUpdate` (`PATCH /api/v1/rooms/{room_id}/members/{principal_id}`) | `contracts/examples/bot-pause.json` exercises the room-only availability request. `RoomMember` returns the saved status. |
| OpenAPI operation | `roomMemberRemove` (`DELETE /api/v1/rooms/{room_id}/members/{principal_id}`) | Schema-validated in `contracts/openapi.yaml` (`RoomMemberRemovalResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomInvitationsList` (`GET /api/v1/rooms/{room_id}/invitations`) | Schema-validated in `contracts/openapi.yaml` (`RoomInvitationList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomInvitationCreate` (`POST /api/v1/rooms/{room_id}/invitations`) | Schema-validated in `contracts/openapi.yaml` (`RoomInvitation`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomInvitationRevoke` (`POST /api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke`) | Schema-validated in `contracts/openapi.yaml` (`RoomInvitation`; no dedicated golden fixture yet) |
| OpenAPI operation | `invitationGet` (`GET /api/v1/invitations/{invitation_id}`) | Schema-validated in `contracts/openapi.yaml` (`RoomInvitationPreview`; no dedicated golden fixture yet) |
| OpenAPI operation | `invitationAccept` (`POST /api/v1/invitations/{invitation_id}/accept`) | Schema-validated in `contracts/openapi.yaml` (`RoomInvitationAcceptResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomMessagePreview` (`POST /api/v1/rooms/{room_id}/messages/preview`) | `contracts/examples/message-preview.json` (`RoomMessagePreviewResult`) |
| OpenAPI operation | `roomMessagesList` (`GET /api/v1/rooms/{room_id}/messages`) | Schema-validated in `contracts/openapi.yaml` (`RoomMessageList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomMessageCreate` (`POST /api/v1/rooms/{room_id}/messages`) | `contracts/examples/message-create.json` (`RoomMessageCreateResult`) |
| OpenAPI operation | `roomTurnsList` (`GET /api/v1/rooms/{room_id}/turns`) | Schema-validated in `contracts/openapi.yaml` (`RoomTurnList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomTurnGet` (`GET /api/v1/rooms/{room_id}/turns/{turn_id}`) | `contracts/examples/room-turn.json` (`RoomTurn`) |
| OpenAPI operation | `roomTurnCancel` (`POST /api/v1/rooms/{room_id}/turns/{turn_id}/cancel`) | `contracts/examples/room-turn.json` (`RoomTurn` response schema shape; no cancelled-turn state fixture yet) |
| OpenAPI operation | `roomRunCancel` (`POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`) | Schema-validated in `contracts/openapi.yaml` (`BotRunCancelResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomHandoffCreate` (`POST /api/v1/rooms/{room_id}/handoffs`) | Schema-validated in `contracts/openapi.yaml` (`RoomHandoffResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomMandateVersionsList` (`GET /api/v1/rooms/{room_id}/mandate/versions`) | Schema-validated in `contracts/openapi.yaml` (`MandateVersionList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomBriefingRebrief` (`POST /api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief`) | Schema-validated in `contracts/openapi.yaml` (`RoomRebriefResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomSearch` (`GET /api/v1/rooms/{room_id}/search`) | Schema-validated in `contracts/openapi.yaml` (`RoomSearchResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomPinsList` (`GET /api/v1/rooms/{room_id}/pins`) | Schema-validated in `contracts/openapi.yaml` (`RoomPinList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomPinCreate` (`POST /api/v1/rooms/{room_id}/pins`) | Schema-validated in `contracts/openapi.yaml` (`RoomPin`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomPinDelete` (`DELETE /api/v1/rooms/{room_id}/pins/{pin_id}`) | Schema-validated in `contracts/openapi.yaml` (`RoomPinDeleteResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomReadStateGet` (`GET /api/v1/rooms/{room_id}/read-state`) | Schema-validated in `contracts/openapi.yaml` (`RoomReadState`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomReadStateUpdate` (`PUT /api/v1/rooms/{room_id}/read-state`) | Schema-validated in `contracts/openapi.yaml` (`RoomReadState`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomDraftGet` (`GET /api/v1/rooms/{room_id}/draft`) | Schema-validated in `contracts/openapi.yaml` (`RoomDraftResponse`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomDraftUpsert` (`PUT /api/v1/rooms/{room_id}/draft`) | Schema-validated in `contracts/openapi.yaml` (`RoomDraft`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomDraftDelete` (`DELETE /api/v1/rooms/{room_id}/draft`) | Schema-validated in `contracts/openapi.yaml` (`RoomDraftDeleteResult`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomPresenceGet` (`GET /api/v1/rooms/{room_id}/presence`) | Schema-validated in `contracts/openapi.yaml` (`RoomPresenceSnapshot`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomPresenceUpdate` (`PUT /api/v1/rooms/{room_id}/presence`) | Schema-validated in `contracts/openapi.yaml` (`RoomPresenceSnapshot`; no dedicated golden fixture yet) |
| OpenAPI operation | `preferencesGet` (`GET /api/v1/preferences`) | `contracts/examples/preferences.json` |
| OpenAPI operation | `preferencesUpdate` (`PUT /api/v1/preferences`) | `contracts/examples/preferences.json` |
| OpenAPI operation | `botsList` (`GET /api/v1/bots`) | `contracts/examples/runtime-bots.json` (`BotList`) |
| OpenAPI operation | `botsCreate` (`POST /api/v1/bots`) | Schema-validated in `contracts/openapi.yaml` (`BotDetail`; no dedicated create-response fixture yet) |
| OpenAPI operation | `botGet` (`GET /api/v1/bots/{bot_id}`) | Schema-validated in `contracts/openapi.yaml` (`BotDetail`; no dedicated single-bot fixture yet) |
| OpenAPI operation | `botUpdate` (`PATCH /api/v1/bots/{bot_id}`) | Schema-validated in `contracts/openapi.yaml` (`BotDetail`; no dedicated update-response fixture yet) |
| OpenAPI operation | `roomRunsList` (`GET /api/v1/rooms/{room_id}/runs`) | Schema-validated in `contracts/openapi.yaml` (`RuntimeBotRunList`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomRunGet` (`GET /api/v1/rooms/{room_id}/runs/{run_id}`) | Schema-validated in `contracts/openapi.yaml` (`RuntimeBotRunDetail`; no dedicated golden fixture yet) |
| OpenAPI operation | `toolsList` (`GET /api/v1/tools`) | Schema-validated in `contracts/openapi.yaml` (`ToolManifestList`; no dedicated golden fixture yet) |
| OpenAPI operation | `toolsCreate` (`POST /api/v1/tools`) | Schema-validated in `contracts/openapi.yaml` (`ToolManifest`; no dedicated golden fixture yet) |
| OpenAPI operation | `toolVersionGet` (`GET /api/v1/tools/{tool_id}/versions/{version}`) | Schema-validated in `contracts/openapi.yaml` (`ToolManifest`; no dedicated golden fixture yet) |
| OpenAPI operation | `toolVersionUpdate` (`PATCH /api/v1/tools/{tool_id}/versions/{version}`) | Schema-validated in `contracts/openapi.yaml` (`ToolManifest`; no dedicated golden fixture yet) |
| OpenAPI operation | `roomToolCallGet` (`GET /api/v1/rooms/{room_id}/tool-calls/{tool_call_id}`) | Schema-validated in `contracts/openapi.yaml` (`ToolCallReceipt`; no dedicated golden fixture yet) |
| OpenAPI operation | `meApprovalsList` (`GET /api/v1/me/approvals`) | `contracts/examples/runtime-approvals.json` (`ApprovalList`) |
| OpenAPI operation | `meApprovalDecide` (`POST /api/v1/me/approvals/{approval_id}/decision`) | `contracts/examples/approval-decision.json` (`ApprovalDecisionResult`) |
| OpenAPI operation | `auditEventsList` (`GET /api/v1/audit/events`) | Schema-validated in `contracts/openapi.yaml` (`RuntimeAuditEventList`; no dedicated golden fixture yet) |
| OpenAPI operation | `servicesList` (`GET /api/v1/me/services`) | `contracts/examples/services.json` (`ServiceBindingList`) |
| OpenAPI operation | `serviceConnect` (`POST /api/v1/me/services`) | Schema-validated in `contracts/openapi.yaml` (`ServiceBinding`; no dedicated connect-response fixture yet) |
| OpenAPI operation | `serviceGet` (`GET /api/v1/me/services/{binding_id}`) | Schema-validated in `contracts/openapi.yaml` (`ServiceBinding`; no dedicated single-binding fixture yet) |
| OpenAPI operation | `serviceUpdate` (`PATCH /api/v1/me/services/{binding_id}`) | Schema-validated in `contracts/openapi.yaml` (`ServiceBinding`; no dedicated update-response fixture yet) |
| OpenAPI operation | `serviceRevoke` (`POST /api/v1/me/services/{binding_id}/revoke`) | Schema-validated in `contracts/openapi.yaml` (`ServiceRevokeResult`; no dedicated revoke-response fixture yet) |
| OpenAPI operation | `disclosuresList` (`GET /api/v1/me/disclosures`) | Schema-validated in `contracts/openapi.yaml` (`DisclosureList`; API-test validated in `T405`) |
| OpenAPI operation | `disclosureDecide` (`POST /api/v1/me/disclosures/{disclosure_id}/decide`) | Schema-validated in `contracts/openapi.yaml` (`DisclosureDecisionResult`; API-test validated in `T405`) |
| OpenAPI operation | `memoriesList` (`GET /api/v1/memories`) | `contracts/examples/memories.json` (`MemoryList`) |
| OpenAPI operation | `memoryCreate` (`POST /api/v1/memories`) | Schema-validated in `contracts/openapi.yaml` (`MemoryItem`; no dedicated create-response fixture yet) |
| OpenAPI operation | `memoryGet` (`GET /api/v1/memories/{memory_id}`) | Schema-validated in `contracts/openapi.yaml` (`MemoryItem`; no dedicated single-memory fixture yet) |
| OpenAPI operation | `memoryUpdate` (`PATCH /api/v1/memories/{memory_id}`) | Schema-validated in `contracts/openapi.yaml` (`MemoryItem`; no dedicated update-response fixture yet) |
| OpenAPI operation | `memoryCorrect` (`POST /api/v1/memories/{memory_id}/correct`) | Schema-validated in `contracts/openapi.yaml` (`MemoryCorrectionResult`; API-test validated in `T409`) |
| OpenAPI operation | `memoryForget` (`DELETE /api/v1/memories/{memory_id}`) | Schema-validated in `contracts/openapi.yaml` (`MemoryForgetResult`; API-test validated in `T410`) |
| OpenAPI operation | `memorySuggestionsList` (`GET /api/v1/memories/suggestions`) | Schema-validated in `contracts/openapi.yaml` (`MemorySuggestionList`; API-test validated in `T408`) |
| OpenAPI operation | `memorySuggestionDecide` (`POST /api/v1/memories/suggestions/{suggestion_id}/decide`) | Schema-validated in `contracts/openapi.yaml` (`MemorySuggestionDecisionResult`; API-test validated in `T408`) |
| OpenAPI operation | `privacyExportCreate` (`POST /api/v1/me/exports`) | Schema-validated in `contracts/openapi.yaml` (`PrivacyExport`; API-test validated in `T409`) |
| OpenAPI operation | `deletionsList` (`GET /api/v1/me/deletions`) | Schema-validated in `contracts/openapi.yaml` (`DeletionStatusList`; API-test validated in `T410`) |
| OpenAPI operation | `roomPrivacyPolicyGet` (`GET /api/v1/rooms/{room_id}/privacy-policy`) | Schema-validated in `contracts/openapi.yaml` (`RoomPrivacyPolicy`; API-test validated in `T405`) |
| OpenAPI operation | `roomPrivacyPolicyUpdate` (`PUT /api/v1/rooms/{room_id}/privacy-policy`) | Schema-validated in `contracts/openapi.yaml` (`RoomPrivacyPolicy`; API-test validated in `T405`) |
| OpenAPI operation | `portfolioImportCreate` (`POST /api/v1/portfolio/imports`) | `contracts/examples/portfolio-import.json` (`PortfolioImportRecord`) |
| OpenAPI operation | `portfolioImportLatestGet` (`GET /api/v1/portfolio/imports/latest`) | `contracts/examples/portfolio-import.json` (`PortfolioImportRecord`) |
| OpenAPI operation | `catalogGet` (`GET /api/v1/catalog`) | `contracts/examples/bot-catalog.json` |
| OpenAPI operation | `catalogSkillCreate` (`POST /api/v1/catalog/skills`) | `contracts/examples/bot-catalog.json` (`CatalogSkillRecord` item) |
| OpenAPI operation | `catalogSkillUpdate` (`PATCH /api/v1/catalog/skills/{id}`) | `contracts/examples/bot-catalog.json` (`CatalogSkillRecord` item) |
| OpenAPI operation | `catalogSkillDelete` (`DELETE /api/v1/catalog/skills/{id}`) | `contracts/examples/catalog-deletion.json` |
| OpenAPI operation | `catalogPluginCreate` (`POST /api/v1/catalog/plugins`) | `contracts/examples/bot-catalog.json` (`CatalogPluginRecord` item) |
| OpenAPI operation | `catalogPluginUpdate` (`PATCH /api/v1/catalog/plugins/{id}`) | `contracts/examples/bot-catalog.json` (`CatalogPluginRecord` item) |
| OpenAPI operation | `catalogPluginDelete` (`DELETE /api/v1/catalog/plugins/{id}`) | `contracts/examples/catalog-deletion.json` |
| OpenAPI operation | `catalogMcpCreate` (`POST /api/v1/catalog/mcps`) | `contracts/examples/bot-catalog.json` (`CatalogMcpRecord` item) |
| OpenAPI operation | `catalogMcpUpdate` (`PATCH /api/v1/catalog/mcps/{id}`) | `contracts/examples/bot-catalog.json` (`CatalogMcpRecord` item) |
| OpenAPI operation | `catalogMcpDelete` (`DELETE /api/v1/catalog/mcps/{id}`) | `contracts/examples/catalog-deletion.json` |
| OpenAPI operation | `catalogMcpDiscover` (`POST /api/v1/catalog/mcps/{id}/discover`) | `contracts/examples/mcp-discovery.json` |
| OpenAPI operation | `botLoadoutsList` (`GET /api/v1/bot-loadouts`) | `contracts/examples/bot-loadout.json` (nested `loadout` item) |
| OpenAPI operation | `botLoadoutGet` (`GET /api/v1/bots/{bot_id}/loadout`) | `contracts/examples/bot-loadout.json` |
| OpenAPI operation | `botLoadoutUpdate` (`PUT /api/v1/bots/{bot_id}/loadout`) | `contracts/examples/bot-loadout.json` and `contracts/examples/bot-access-update.json` |
| OpenAPI operation | `botHeartbeatPulse` (`POST /api/v1/bots/{bot_id}/heartbeat/pulse`) | `contracts/examples/heartbeat-pulse.json` |
| OpenAPI operation | `marketHistory` (`POST /api/v1/market/history`) | `contracts/examples/market-history.json` (`MarketHistory`) · Owner-initiated, private live chart only. No room publication, evidence ingestion or service grant. |
| OpenAPI operation | `voiceStatusGet` (`GET /api/v1/voice/status`) | Schema-validated in `contracts/openapi.yaml` (`VoiceStatus`) · Credential-free local Anvil Voice readiness probe; reports `configured=false` in synthetic mode. |
| OpenAPI operation | `voiceTranscribe` (`POST /api/v1/voice/transcribe`) | Schema-validated in `contracts/openapi.yaml` (`VoiceTranscribeResult`) · Authenticated live-mode STT preview and `llm.voice` tidy-up; fails closed `403` in synthetic mode. |
| OpenAPI operation | `marketTickerGet` (`GET /api/v1/market/ticker`) | `contracts/examples/market-ticker.json` (`MarketTickerResponse`) · Authenticated human callers; synthetic deterministic tape or cached live hybrid quotes without exposing owner holdings to non-owners. |
| OpenAPI operation | `liveProvidersStatusGet` (`GET /api/v1/live/providers/status`) | `contracts/examples/provider-status.json` (`LiveProvidersStatus`) |
| OpenAPI operation | `marketCompare` (`GET /api/v1/market/compare`) | `contracts/examples/market-compare.json` (`MarketCompareResponse`) |
| OpenAPI operation | `macroYieldCurve` (`GET /api/v1/macro/yield-curve`) | `contracts/examples/yield-curve.json` (`YieldCurveResponse`) |
| OpenAPI operation | `portfolioPositionsGet` (`GET /api/v1/portfolio/positions`) | `contracts/examples/portfolio-positions.json` (`PortfolioPositionsResponse`) · Owner-only. |
| OpenAPI operation | `portfolioPositionsUpdate` (`PUT /api/v1/portfolio/positions`) | `contracts/examples/portfolio-positions.json` (`PortfolioPositionsResponse`) · Owner-only with optimistic concurrency (`expected_revision`). |
| OpenAPI operation | `roomChartSnapshotCreate` (`POST /api/v1/rooms/{room_id}/chart-snapshots`) | `contracts/examples/chart-snapshot.json` (`ChartSnapshotCard`) · Server-authored snapshot card. |
| OpenAPI operation | `roomDocumentsList` (`GET /api/v1/rooms/{room_id}/documents`) | `contracts/openapi.yaml` (`DocumentListResponse`) · Scope-filtered room document listing and vault usage. |
| OpenAPI operation | `roomDocumentUpload` (`POST /api/v1/rooms/{room_id}/documents`) | `contracts/examples/document-attached.json` (`DocumentRecord`) · Explicit-scope local document upload and indexing. |
| OpenAPI operation | `roomDocumentDelete` (`DELETE /api/v1/rooms/{room_id}/documents/{document_id}`) | `contracts/openapi.yaml` (`DocumentDeleteResult`) · Atomic document deletion and blob refcount decrement. |
| OpenAPI operation | `roomDocumentExcerptsGet` (`GET /api/v1/rooms/{room_id}/documents/{document_id}/excerpts`) | `contracts/openapi.yaml` (`DocumentExcerptListResponse`) · Authorized page/row-numbered document excerpts. |
| OpenAPI operation | `roomWorkflowRun` (`POST /api/v1/rooms/{room_id}/workflows/run`) | `contracts/openapi.yaml` (`RoomWorkflowRunResult`) · Server-planned `/brief`, `/compare`, `/earnings`, and `/macro` specialist swarm execution. |
| OpenAPI operation | `roomBriefsList` (`GET /api/v1/rooms/{room_id}/briefs`) | `contracts/openapi.yaml` (`CompiledBriefListResponse`) · Versioned compiled investment briefs visible to the room. |
| OpenAPI operation | `roomBriefCompile` (`POST /api/v1/rooms/{room_id}/briefs`) | `contracts/examples/compiled-brief.json` (`CompiledBrief`) · Immutable compiled brief with fail-closed shared-room redaction. |
| OpenAPI operation | `roomBriefMarkdownGet` (`GET /api/v1/rooms/{room_id}/briefs/{brief_id}/markdown`) | `contracts/openapi.yaml` (`text/markdown`) · Offline deterministic Markdown export with `Cache-Control: no-store`. |
| OpenAPI operation | `roomThesesList` (`GET /api/v1/rooms/{room_id}/theses`) | `contracts/openapi.yaml` (`ThesisEntryListResponse`) · Room-scoped thesis journal listing and due-for-review count. |
| OpenAPI operation | `roomThesisCreate` (`POST /api/v1/rooms/{room_id}/theses`) | `contracts/examples/thesis-entry.json` (`ThesisEntry`) · Dated thesis creation with UTC normalization and viewer-role denial. |
| OpenAPI operation | `roomThesisUpdate` (`PATCH /api/v1/rooms/{room_id}/theses/{thesis_id}`) | `contracts/examples/thesis-entry.json` (`ThesisEntry`) · Optimistic-concurrency thesis update denying viewer roles. |
| OpenAPI operation | `roomThesisDelete` (`DELETE /api/v1/rooms/{room_id}/theses/{thesis_id}`) | `contracts/openapi.yaml` (`ThesisDeleteResult`) · Atomic thesis entry deletion denying viewer roles. |
| OpenAPI operation | `roomCatalystsList` (`GET /api/v1/rooms/{room_id}/catalysts`) | `contracts/examples/catalysts.json` (`RoomCatalystsResponse`) · Official FOMC/BLS schedules and explicitly labeled SEC filing-cadence estimates in UTC. |
| OpenAPI operation | `roomCatalystHeartbeatGet` (`GET /api/v1/rooms/{room_id}/catalyst-heartbeat`) | `contracts/openapi.yaml` (`RoomCatalystHeartbeatConfig`) · Room Catalyst Heartbeat schedule, `22:00–07:00` quiet hours, and IANA timezone config. |
| OpenAPI operation | `roomCatalystHeartbeatUpdate` (`PUT /api/v1/rooms/{room_id}/catalyst-heartbeat`) | `contracts/openapi.yaml` (`RoomCatalystHeartbeatConfig`) · Optimistic-concurrency update of Catalyst Heartbeat and timezone preferences. |
| OpenAPI problem response | `ValidationProblem` (`400`, `application/problem+json`) | `contracts/examples/problem.json` |
| OpenAPI problem response | `RuntimeConflictProblem` (`409`, `application/problem+json`) | Schema- and conflict-variant-validated in `contracts/openapi.yaml` & `contracts/validate.py` |
| OpenAPI problem response | `PrivacyConflictProblem` (`409`, `application/problem+json`) | Schema- and conflict-variant-validated in `contracts/openapi.yaml` & `contracts/validate.py` |
| OpenAPI problem response | `PortfolioImportConflictProblem` (`409`, `application/problem+json`) | Schema- and conflict-variant-validated in `contracts/openapi.yaml` & `contracts/validate.py` |
| OpenAPI problem response | `PortfolioConflictProblem` (`409`, `application/problem+json`) | Schema- and conflict-variant-validated in `contracts/openapi.yaml` & `contracts/validate.py` |
| SSE durable event | `submission.filing` | `contracts/examples/events.stream.txt` (frame `id: 39`) |
| SSE durable event | `contribution.created` | `contracts/examples/events.stream.txt` (frames `id: 40`, `id: 41`) |
| SSE durable event | `artifact.published` | `contracts/examples/events.stream.txt` (frame `id: 42`) |
| SSE durable event | `mandate.updated` | `contracts/examples/events.stream.txt` (frame `id: 38`) |
| SSE durable event | `room.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `room.archived` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `room.expired` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `member.joined` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `member.removed` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `invitation.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `message.created` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `turn.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `bot.run.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (canonical dotted v1 event name; no `events.stream.txt` transcript frame yet) |
| SSE durable event | `handoff.created` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `pin.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `read.state.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (canonical dotted v1 event name; no `events.stream.txt` transcript frame yet) |
| SSE durable event | `botrun.status` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `toolcall.status` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `approval.requested` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `approval.resolved` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `service.revoked` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `disclosure.requested` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `disclosure.resolved` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `memory.updated` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `deletion.progressed` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `portfolio.imported` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE durable event | `document.attached` | Schema- and entity-binding-validated in `contracts/events.yaml` (no `events.stream.txt` transcript frame yet) |
| SSE room list signal | `room.created` | `contracts/examples/room-list-invalidation.json` on `roomListEvents` |
| SSE control frame | `heartbeat` | `contracts/examples/events.stream.txt` (interleaved keep-alive frames) |
| SSE control frame | `reset` | `contracts/examples/events.stream.txt` (terminal `replay_expired` frame) |
