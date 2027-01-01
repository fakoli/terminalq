# Project: TerminalQ Standalone — Native Rust Local Document Vault, PDF/CSV Attachments & Citation Grounding

**Depends on PRDs:** terminalq-04-memory-services, terminalq-07-live-intelligence, terminalq-11-native-accounts

## Summary

Build an institutional-grade, `$0/month`, pure-Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85) **Local Document Vault** backed strictly by SHA-256 content-addressed files under `workspace/{mode}/data/documents/` (`25 MiB`/file cap, `2 GiB` default vault cap) and built-in **SQLite FTS5**—enabling drag-and-drop text PDFs, earnings transcripts, pitch decks, CSVs, and Markdown notes with exact page- and row-numbered citations, fail-closed **Owner-private vs. Room-shared** scope isolation, live bot `document_retrieve` integration, and clickable inline citation jumps right into the Inspector **Sources** tab.

No external object storage, no external vector database, no cloud or host OCR sidecars (scanned image-only PDFs report `image_only_no_text` honestly), and no Python/Node extraction subprocesses are used.

## Problem Statement & Why Now

Public feeds alone never contain every document a research team uses: broker PDFs, licensed earnings transcripts, internal spreadsheets, and due-diligence memos drive real decisions. Today:

1. `document_retrieve` exists only as a catalog entry—live bots cannot search or quote user-supplied documents.
2. Users cannot attach PDFs, CSVs, or text files in the composer with explicit privacy scopes.
3. Inline citations in replies are static labels rather than interactive jumps to exact source excerpts and Conflict Ledger entries.

## Target Users & Journeys

- **Analyst reviewing an earnings transcript:** Drags `Q3-transcript.pdf` into the composer, explicitly selects **Owner private** or **Shared in room**, asks `@Quill` what management said about gross-margin guidance, and receives a verbatim quote citing `Q3-transcript.pdf · p.14` that jumps directly to the passage in the Inspector **Sources** tab.
- **Team collaborating on a due-diligence CSV:** Uploads a room-shared supplier spreadsheet; members within history grants can inspect cited rows, while owner-private documents stay invisible to everyone else and require explicit approval before quotes leave private scope.
- **Privacy owner auditing or purging a room:** Deletes a document or purges a room and observes both the content-addressed blob and its SQLite FTS5 chunks removed atomically in the 7-surface privacy purge grid.

## Goals

- Extract, chunk, and index text PDFs (reporting `image_only_no_text` for scanned PDFs with zero OCR sidecars), RFC 4180 CSVs, Markdown, and plain text natively in safe Rust with exact 1-based page/row/offset provenance using built-in SQLite FTS5 (BM25 ranking).
- Enforce content-addressed storage safety (SHA-256 deduplication with ref-counting, magic-byte validation, `25 MiB`/file cap, `2 GiB` default vault cap, symlink/path-traversal defense) using only local disk and SQLite.
- Enforce explicit fail-closed **Owner-private vs. Room-shared** scope across REST APIs, `member_access.rs`, join-forward history boundaries, bot `document_retrieve`, and atomic purge cascades.
- Display composer attachment controls (icon-only button + drag-and-drop with explicit scope selection) and interactive inline citation chips that open the Inspector **Sources** tab directly to the exact excerpt and any Conflict Ledger row.

## Non-Goals

- External cloud object storage, hosted vector/embedding APIs, or subprocess PDF/Python extraction binaries.
- Cloud or host OCR of scanned image-only PDFs (report `image_only_no_text` clearly instead of guessing or calling OCR tools).
- Defaulting silently to room-shared visibility or exposing owner-private documents to invited members or shared-room bots.
- Breaking changes to `/api/v1` or modifying `contracts/v1-baseline.json`.

## Success Metrics & KPIs

- **Extraction & citation accuracy:** 100% of multi-page text PDF, RFC 4180 CSV, and Markdown fixtures preserve exact 1-based page/row indices and verbatim quotes; scanned image-only PDFs fail honestly with `image_only_no_text`.
- **Isolation & purge integrity:** 0 cross-room or cross-principal chunk leaks in FTS5 search; 0 orphan blobs or FTS5 rows remaining after document delete or room purge.
- **Footprint & cost:** `$0.00` external cost; strictly bounded within `25 MiB`/file and `2 GiB` default vault cap; deterministic offline tests in CI.

## Requirements

- R001: Persist uploaded files locally under `workspace/{mode}/data/documents/` addressed by SHA-256 digest (separate per `synthetic`/`live` mode), enforcing magic-byte verification (`%PDF-`) for `application/pdf`, and strict UTF-8 decoding, NUL-byte and known-executable magic-byte rejection, plus RFC 4180 structural validation for `text/csv`, `text/markdown`, and `text/plain`. Enforce strict caps (`25 MiB`/file default and `2 GiB` configurable workspace vault cap), symlink-safe atomic writes, and path-traversal rejection. Never execute uploaded content or shell out to external parsers.
- R002: Extract text natively in safe Rust preserving exact provenance: 1-based page numbers for text PDFs (explicitly returning `image_only_no_text` for scanned PDFs with zero extractable text, with zero OCR), header-aware 1-based row numbers for RFC 4180 CSVs, and heading/section offsets for Markdown/plain text. Chunk passages deterministically within bounded character budgets.
- R003: Index document chunks in a local SQLite FTS5 virtual table with BM25 ranking storing `(document_id, room_id, scope, owner_principal_id, chunk_seq, page_or_row, char_start, char_end, text)`. Require explicit scope (`owner_private` | `room_shared`) on every upload; enforce zero cross-principal or cross-room leakage at the SQL query boundary.
- R004: Separate ACL revocation from atomic content deletion: revoking a member's room access or a bot's tool grant must immediately block that principal from querying or reading documents **without** deleting `room_shared` FTS5 rows, metadata, or blobs needed by the owner and remaining authorized members. Deleting a document or purging a room integrates into `terminalq-04-memory-services` retention and the 7-surface privacy purge grid to atomically remove FTS5 rows, metadata, and unreferenced SHA-256 blobs (safely reference-counted across distinct scopes).
- R005: Wire live bot tool `document_retrieve` in `crates/terminalq-api/src/bot_tools_live.rs` to search only documents authorized for the invoking room, principal, and join-forward history boundary—and inside **shared rooms** (any room with non-owner members or shared visibility), restrict queries strictly to `scope = 'room_shared'` even when the owner invokes the bot, unless an explicit `04-memory-services` disclosure approval gate is triggered—returning bounded verbatim passages as `EvidenceEnvelope` items (`doc_<id>#p<N>` or `doc_<id>#r<N>`) with `license_class: "user_supplied"`.
- R006: Extend `contracts/openapi.yaml` strictly additively with document upload, list, chunk/excerpt read, and delete endpoints under `/api/v1/rooms/{room_id}/documents` (with `Cache-Control: no-store`, RFC 9457 error shapes, `member_access.rs` scoping, and golden examples) plus durable SSE event `document.attached` in `contracts/events.yaml`. Regenerate `apps/web/src/api/schema.d.ts`.
- R007: Add a composer attachment control (icon-only paperclip button with hover tooltip per `DESIGN.md` + drag-and-drop dropzone) in `RoomComposer.tsx` requiring explicit scope selection (`Owner private` vs. `Shared in room`) with zero silent default to shared, displaying byte/type hints, upload progress, and verbatim server errors.
- R008: Convert inline citation chips (`[ev_...]`, `doc_... p.14`, filing/source tags) into keyboard-accessible buttons across `MessageBody.tsx` and brief cards that expand the Inspector if collapsed, switch to **Sources**, scroll and focus directly to the exact excerpt, and display source metadata, license badge, and any associated Conflict Ledger row.

## Architecture & Technical Constraints

- Pure safe Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85) with SQLite FTS5 built in; zero external object storage, vector DBs, OCR daemons, or subprocess parsers.
- Deduplicated SHA-256 blobs use SQLite reference counting so deleting one room's copy never deletes another authorized room's blob, while deleting the last reference unlinks the file cleanly inside the workspace directory.
- Keep `owner_private` documents excluded from `room_shared` search/context and member views even inside shared rooms; respect join-forward `history_visible_from_seq` for `room_shared` documents.
- Preserve `DESIGN.md` icon-only composer button conventions (hover tooltip, accessible name, `>= 36px` mobile tap target, zero layout shift).

## Edge Cases & Failure Modes

- Spoofed file extensions (e.g., executable renamed `.pdf`), oversize files (`> 25 MiB`), full vault quota (`> 2 GiB`), or symlink-escaped paths must fail closed with zero persisted rows or blobs.
- Scanned image-only PDFs with zero embedded text streams must return `image_only_no_text` cleanly without hanging, guessing, or calling OCR.
- Malformed CSV quotes, invalid UTF-8 sequences, or encrypted/password-protected PDFs must return typed RFC 9457 `400 ValidationProblem` errors.
- Two scopes storing identical SHA-256 bytes must remain independently searchable and purgeable; deleting one copy must leave the other intact.
- Members joining after a `room_shared` document upload must not see pre-history-grant chunks; `owner_private` documents must never leak to non-owners or shared-room bot turns.
- Clicking a citation pointing to a deleted or revoked document must display honest unavailable status instead of a broken jump target.

## Acceptance Criteria

- When spoofed MIME types, files above `25 MiB`, vault allocations above `2 GiB`, or symlink-escaped paths are uploaded, then ingestion fails closed with zero persisted rows or blobs.
- When a multi-page text PDF, RFC 4180 CSV, or Markdown fixture is extracted, then every chunk maps back to its exact 1-based page/row/offset; image-only PDFs report `image_only_no_text`.
- When two scopes upload identical bytes, then one blob is stored with refcount `2`, deleting one leaves the other readable, and deleting the last removes the blob from disk.
- When a member searches inside a shared room, then zero `owner_private` chunks and zero pre-history-grant `room_shared` chunks are ever returned.
- When a room is purged, then all associated FTS5 rows, metadata rows, and unreferenced blobs are removed atomically.
- When an authorized bot invokes `document_retrieve`, then quotes cite exact document IDs, page/row numbers, and `license_class: "user_supplied"`.
- When attaching a file in a shared room, then upload cannot submit until scope (`Owner private` vs. `Shared in room`) is explicitly chosen.
- When clicking an inline citation chip while the Inspector is collapsed, then the Inspector opens to **Sources** focused on the matching source excerpt and any Conflict Ledger row.

## Risks

- Complex real-world PDF font encodings or compressed object streams can yield partial text; mitigate by testing against diverse fixture PDFs and surfacing honest extraction status warnings.
- Large uploads could stall async HTTP workers; mitigate with bounded byte streaming and offloading extraction onto `tokio::task::spawn_blocking`.
- Ref-count drift between SQLite rows and disk blobs could leak space or unlink live data; mitigate with transactional ref-count updates and a consistency test covering concurrent deletes.

## Rollout, Observability & Rollback

- Gate document routes strictly under existing room authentication and `member_access.rs` checks; expose per-room document count and vault byte usage vs. the `2 GiB` cap in privacy/diagnostics without exposing filenames across scopes.
- Run offline unit/integration tests for ingestion, extraction, FTS5 isolation, and purge cascades prior to merging; verify composer attachments and citation jumps via `ux-verify --webkit-mobile`.
- Roll back safely by reverting the focused PR commits; stored blobs under `workspace/{mode}/data/documents/` remain isolated from core room transcripts.

## Decisions

- D001: **SQLite FTS5 over external vector DBs:** Financial filings, transcripts, and spreadsheets depend on exact ticker, metric, date, and clause matching; built-in FTS5 BM25 delivers deterministic, `$0`, zero-ops retrieval.
- D002: **Ref-counted local content-addressed blobs (`25 MiB`/file, `2 GiB` default vault cap):** Identical files uploaded in separate scopes share disk space via SHA-256 while preserving completely independent metadata, FTS5 rows, and purge lifecycles.
- D003: **Pure-Rust text PDF extraction only (no OCR):** Report `image_only_no_text` honestly for scanned PDFs with zero host or cloud OCR sidecars.
- D004: **Fail-closed explicit upload scope:** Never default silently to sharing a file with a room; require explicit selection labeled `Owner private` vs. `Shared in room`.
- D005: **Uniform interactive citation contract:** Both live API evidence (`ev_*`) and vault excerpts (`doc_*#pN`) use one unified jump path into the Inspector **Sources** tab.

## Features

### F001: Pure-Rust Document Ingestion & Content-Addressed Storage

Safe, symlink-proof local SHA-256 blob storage (`25 MiB`/file, `2 GiB` vault cap) with magic-byte validation and pure-Rust text PDF/CSV/Markdown extraction preserving exact page/row provenance.

**Requirements:** R001, R002

### F002: SQLite FTS5 Search Index, Scope Isolation & Purge Cascades

BM25-ranked local chunk indexing strictly partitioned by principal, room, scope, and history boundary, wired into atomic reference-counted deletion and the privacy purge grid.

**Requirements:** R003, R004

### F003: Live `document_retrieve` Bot Tool & Additive API Contracts

Grounded bot retrieval over authorized documents plus strictly additive `/api/v1` document endpoints, `document.attached` SSE event, and regenerated browser types.

**Requirements:** R005, R006

### F004: Composer Attachments & Clickable Inline Citation Jump

Drag-and-drop and button upload UX with explicit scope selection plus interactive inline citation chips jumping directly to exact excerpts and conflicts in the Inspector **Sources** tab.

**Requirements:** R007, R008

## Tasks

### T1401: Build content-addressed local document store with validation and 2 GiB vault cap

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/documents.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/migrations/

Create SQLite tables for `documents` and `document_blobs` (SHA-256 ref-counted), PDF `%PDF-` magic-byte verification, UTF-8 / NUL-byte / executable-signature rejection for CSV/Markdown/plain text, `25 MiB` per-file cap, `2 GiB` default vault quota enforcement, symlink-safe writes under `workspace/{mode}/data/documents/`, and atomic blob GC on refcount zero.

**Acceptance criteria:**

- When uploading spoofed MIME types, files above `25 MiB`, vault allocations above `2 GiB`, or symlink-escaped paths, then ingestion fails closed with zero persisted rows or blobs.
- When two scopes store identical bytes, then one blob is stored with refcount `2`, deleting one scope leaves the other readable, and deleting the last removes the blob from disk.

**Verification:**

- `cargo test --locked -p terminalq-store documents` (covers 1, 2)

### T1402: Implement pure-Rust text PDF, CSV, and Markdown chunk extractors

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/src/doc_extract.rs, crates/terminalq-live/src/lib.rs

Extract bounded text chunks natively in safe Rust preserving exact 1-based page numbers (text PDFs), header-aware 1-based rows (RFC 4180 CSV), and heading offsets (Markdown/text), returning `image_only_no_text` for scanned PDFs with zero OCR sidecars.

**Acceptance criteria:**

- When extracting a multi-page text PDF, CSV, or Markdown fixture, then every chunk maps back to its exact 1-based page/row number and bounded character range.
- When extracting an image-only PDF fixture or corrupted file, then extraction reports `image_only_no_text` or typed validation failure without panicking or calling external tools.

**Verification:**

- `cargo test --locked -p terminalq-live doc_extract` (covers 1, 2)

### T1403: Wire SQLite FTS5 chunk index, scope filters, and purge cascade

**Feature:** F002
**Priority:** critical
**Type:** feature
**Dependencies:** T1401
**Likely files:** crates/terminalq-store/src/document_search.rs, crates/terminalq-api/src/privacy_purge.rs

Create the FTS5 virtual table and BM25 query layer enforcing room, principal, `owner_private`/`room_shared` scope, and join-forward history predicates at SQL level, plus atomic cleanup inside the 7-surface privacy purge grid.

**Acceptance criteria:**

- When a member searches inside a shared room, then zero `owner_private` chunks and zero pre-history-grant `room_shared` chunks are ever returned.
- When a room is purged, then all associated FTS5 rows, metadata rows, and unreferenced blobs are removed atomically.

**Verification:**

- `cargo test --locked -p terminalq-store document_search` (covers 1)
- `cargo test --locked -p terminalq-api privacy_purge` (covers 2)

### T1404: Add additive document API contracts, SSE event, and regenerated web types

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/examples/document-attached.json, apps/web/src/api/schema.d.ts

Declare strictly additive upload/list/excerpt/delete routes under `/api/v1/rooms/{room_id}/documents` (`Cache-Control: no-store`, RFC 9457 error shapes) and durable SSE event `document.attached` with golden example and regenerated TypeScript declarations.

**Acceptance criteria:**

- When contract validators and compatibility checks run, then OpenAPI, events, examples, and `contracts/v1-baseline.json` pass cleanly.
- When `check:types` runs, then generated declarations match `contracts/openapi.yaml` byte-for-byte.

**Verification:**

- `./scripts/validate-contracts` (covers 1)
- `./scripts/check-contract-compat` (covers 1)
- `npm --prefix apps/web run check:types` (covers 2)

### T1405: Implement document REST handlers, member access guards, and document_retrieve tool

**Feature:** F003
**Priority:** high
**Type:** feature
**Dependencies:** T1401, T1402, T1403, T1404
**Likely files:** crates/terminalq-api/src/documents_api.rs, crates/terminalq-api/src/bot_tools_live.rs, crates/terminalq-api/src/member_access.rs, crates/terminalq-api/src/lib.rs

Wire upload/list/excerpt/delete handlers with `spawn_blocking` extraction, explicit scope enforcement in `member_access.rs`, and live bot tool `document_retrieve` emitting `doc_<id>#p<N>` `EvidenceEnvelope` items with `license_class: "user_supplied"` (restricting shared-room bot queries strictly to `scope = 'room_shared'` even when invoked by the owner).

**Acceptance criteria:**

- When a non-owner member attempts to read or delete an `owner_private` document, or when the owner invokes a bot inside a shared room without disclosure approval, then handlers and `document_retrieve` deny `owner_private` access closed.
- When an authorized bot invokes `document_retrieve`, then quotes cite exact document IDs, page/row numbers, and `license_class: "user_supplied"`.

**Verification:**

- `sh scripts/check-member-access` (covers 1)
- `cargo test --locked -p terminalq-api documents_api` (covers 1, 2)

### T1406: Add composer attachment button and drag-and-drop upload with explicit scope

**Feature:** F004
**Priority:** high
**Type:** feature
**Dependencies:** T1405
**Likely files:** apps/web/src/components/RoomComposer.tsx, apps/web/src/components/DocumentUploadSheet.tsx, apps/web/src/hooks/useRoomDocuments.ts, apps/web/tests/room-documents.test.tsx

Integrate an icon-only attachment button (hover tooltip, `>= 36px` mobile target) and drag-and-drop dropzone requiring explicit `Owner private` vs. `Shared in room` scope selection, progress feedback, and verbatim server errors.

**Acceptance criteria:**

- When attaching a file in a shared room, then upload cannot submit until scope is explicitly selected and server errors display verbatim.
- When rendered in responsive layouts, then the composer remains uncrowded with zero overflow and zero axe violations.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)
- `npm --prefix apps/web run typecheck` (covers 1, 2)

### T1407: Implement clickable inline citation jumps to Inspector Sources excerpts

**Feature:** F004
**Priority:** high
**Type:** feature
**Dependencies:** T1405
**Likely files:** apps/web/src/components/MessageBody.tsx, apps/web/src/components/RoomInspector.tsx, apps/web/src/components/RoomsWorkspaceLayout.tsx, apps/web/tests/citation-jump.test.tsx

Upgrade inline citation chips (`[ev_...]`, `doc_... p.14`, filing links) into keyboard-accessible buttons that expand the Inspector if collapsed, switch to **Sources**, scroll/focus directly to the cited excerpt, and show any matching Conflict Ledger row and license badge.

**Acceptance criteria:**

- When clicking or activating a citation chip while the Inspector is collapsed, then the Inspector opens to **Sources** with focus moved to the exact matching source excerpt.
- When a citation has an unresolvable target or revoked document, then it renders non-misleading unavailable status instead of a dead jump button.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)
- `npm --prefix apps/web run build` (covers 1, 2)
