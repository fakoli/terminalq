import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import {
  parseNightWireSnapshotText,
} from "../src/nightwire/api";
import {
  ApiPayloadError,
  createApiClient,
  type Artifact,
  type Health,
  type Preferences,
  type PreferencesUpdate,
  type Problem,
  type RoomEvent,
  type RoomEventType,
  type RoomList,
  type RoomProfile,
  type RoomRole,
  type RoomSnapshot,
  type RoomSummary,
  type Session,
  type SubmissionRequest,
  type SubmissionResult,
  type ValidationProblem,
} from "../src/api/client";
import { parseMarketHistory } from "../src/api/marketHistory";
import type { components, operations, paths } from "../src/api/schema";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = resolve(WEB_ROOT, "../..");
const OPENAPI_PATH = resolve(REPO_ROOT, "contracts/openapi.yaml");
const EVENTS_CONTRACT_PATH = resolve(REPO_ROOT, "contracts/events.yaml");
const V1_BASELINE_PATH = resolve(REPO_ROOT, "contracts/v1-baseline.json");
const CONTRACT_MATRIX_PATH = resolve(REPO_ROOT, "contracts/contract-matrix.md");
const TRACEABILITY_SCOPE_PATH = resolve(REPO_ROOT, "contracts/traceability-scope.yaml");
const EXAMPLES_DIR = resolve(REPO_ROOT, "contracts/examples");
const SCHEMA_PATH = resolve(WEB_ROOT, "src/api/schema.d.ts");
const PACKAGE_JSON_PATH = resolve(WEB_ROOT, "package.json");
const CI_WORKFLOW_PATH = resolve(REPO_ROOT, ".github/workflows/ci.yml");
const ROOMS_EXAMPLE_PATH = resolve(EXAMPLES_DIR, "rooms.json");
const OPENAPI_TS_CLI = resolve(WEB_ROOT, "node_modules/openapi-typescript/bin/cli.js");

const EXPECTED_GOLDEN_FIXTURES = [
  "access-request.json",
  "access-requests.json",
  "account-action.json",
  "account-mail.json",
  "account-security.json",
  "accounts.json",
  "approval-decision.json",
  "bot-access-update.json",
  "bot-catalog.json",
  "bot-loadout.json",
  "bot-pause.json",
  "catalog-deletion.json",
  "catalysts.json",
  "change-required.json",
  "chart-snapshot.json",
  "compiled-brief.json",
  "document-attached.json",
  "events.stream.txt",
  "health.json",
  "heartbeat-pulse.json",
  "invitation-inbox.json",
  "mail-delivery.json",
  "mandate-update.json",
  "market-compare.json",
  "market-history.json",
  "market-ticker.json",
  "mcp-discovery.json",
  "memories.json",
  "message-create.json",
  "message-preview.json",
  "mode-status.json",
  "night-wire-snapshot.json",
  "portfolio-import.json",
  "portfolio-positions.json",
  "preferences.json",
  "problem.json",
  "provider-status.json",
  "room-detail.json",
  "room-list-invalidation.json",
  "room-snapshot.json",
  "room-turn.json",
  "rooms.json",
  "runtime-approvals.json",
  "runtime-bots.json",
  "services.json",
  "session.json",
  "sign-in-options.json",
  "signed-out.json",
  "submission.json",
  "test-bed-preview.json",
  "test-bed-reset.json",
  "thesis-entry.json",
  "yield-curve.json",
] as const;

const REQUIRED_CONTRACT_SCRIPTS = [
  "./scripts/validate-contracts",
  "./scripts/check-contract-compat",
  "./scripts/check-traceability",
  "./scripts/verify-design-provenance",
  "./scripts/test-contract-tools",
] as const;

const DURABLE_SSE_EVENT_TYPES: readonly RoomEventType[] = [
  "submission.filing",
  "contribution.created",
  "artifact.published",
  "mandate.updated",
];

const EXIT_SUPPRESSION_PATTERN =
  /\|\|\s*(?:true\b|:(?=$|[\s;&|)]))|;\s*(?:true\b|:(?=$|[\s;&|)]))|\bset\s+\+e\b/u;

const YAML_BLOCK_SCALAR_HEADER = /^[|>](?:[+-][1-9]?|[1-9][+-]?)?$/u;

type AssertTrue<Value extends true> = Value;

type ExactType<Actual, Expected> =
  (<T>() => T extends Actual ? 1 : 2) extends <T>() => T extends Expected ? 1 : 2 ? true : false;

type ExpectedOperationIds =
  | "healthGet"
  | "diagnosticsGet"
  | "modeGet"
  | "sessionBootstrap"
  | "sessionLogin"
  | "sessionOptions"
  | "sessionPasskeyStart"
  | "sessionPasskeyFinish"
  | "sessionRecoveryRequest"
  | "sessionRecoveryComplete"
  | "sessionSecurity"
  | "passkeyRegister"
  | "passkeyConfirm"
  | "passkeyRemove"
  | "elevationStart"
  | "elevationConfirm"
  | "emailStart"
  | "emailConfirm"
  | "emailRemove"
  | "testBedPreview"
  | "testBedReset"
  | "accessRequest"
  | "accessRequestList"
  | "accessRequestApprove"
  | "accessRequestDecline"
  | "accountMail"
  | "accountInvite"
  | "accountResend"
  | "invitationEmail"
  | "sessionLogout"
  | "sessionChangePassword"
  | "accountsList"
  | "accountCreate"
  | "accountUpdate"
  | "invitationInbox"
  | "sessionCurrent"
  | "marketHistory"
  | "roomListEvents"
  | "roomsList"
  | "roomsCreate"
  | "roomGet"
  | "roomUpdate"
  | "roomArchive"
  | "roomRenew"
  | "roomPromote"
  | "roomTombstoneGet"
  | "roomSnapshotGet"
  | "roomMandateUpdate"
  | "roomSubmissionCreate"
  | "roomEventsStream"
  | "roomMembersList"
  | "roomMemberUpdate"
  | "roomMemberRemove"
  | "roomInvitationsList"
  | "roomInvitationCreate"
  | "roomInvitationRevoke"
  | "invitationGet"
  | "invitationAccept"
  | "roomMessagePreview"
  | "roomMessagesList"
  | "roomMessageCreate"
  | "roomTurnsList"
  | "roomTurnGet"
  | "roomTurnCancel"
  | "roomRunCancel"
  | "roomHandoffCreate"
  | "roomMandateVersionsList"
  | "roomBriefingRebrief"
  | "roomSearch"
  | "roomPinsList"
  | "roomPinCreate"
  | "roomPinDelete"
  | "roomReadStateGet"
  | "roomReadStateUpdate"
  | "roomDraftGet"
  | "roomDraftUpsert"
  | "roomDraftDelete"
  | "roomPresenceGet"
  | "roomPresenceUpdate"
  | "preferencesGet"
  | "preferencesUpdate"
  | "botsList"
  | "botsCreate"
  | "botGet"
  | "botUpdate"
  | "roomRunsList"
  | "roomRunGet"
  | "toolsList"
  | "toolsCreate"
  | "toolVersionGet"
  | "toolVersionUpdate"
  | "roomToolCallGet"
  | "meApprovalsList"
  | "meApprovalDecide"
  | "auditEventsList"
  | "servicesList"
  | "serviceConnect"
  | "serviceGet"
  | "serviceUpdate"
  | "serviceRevoke"
  | "disclosuresList"
  | "disclosureDecide"
  | "memoriesList"
  | "memoryCreate"
  | "memoryGet"
  | "memoryUpdate"
  | "memoryCorrect"
  | "memoryForget"
  | "memorySuggestionsList"
  | "memorySuggestionDecide"
  | "privacyExportCreate"
  | "deletionsList"
  | "roomPrivacyPolicyGet"
  | "roomPrivacyPolicyUpdate"
  | "portfolioImportCreate"
  | "portfolioImportLatestGet"
  | "catalogGet"
  | "catalogSkillCreate"
  | "catalogSkillUpdate"
  | "catalogSkillDelete"
  | "catalogPluginCreate"
  | "catalogPluginUpdate"
  | "catalogPluginDelete"
  | "catalogMcpCreate"
  | "catalogMcpUpdate"
  | "catalogMcpDelete"
  | "catalogMcpDiscover"
  | "botLoadoutsList"
  | "botLoadoutGet"
  | "botLoadoutUpdate"
  | "botHeartbeatPulse"
  | "voiceStatusGet"
  | "voiceTranscribe"
  | "marketTickerGet"
  | "liveProvidersStatusGet"
  | "marketCompare"
  | "macroYieldCurve"
  | "portfolioPositionsGet"
  | "portfolioPositionsUpdate"
  | "roomChartSnapshotCreate"
  | "roomDocumentsList"
  | "roomDocumentUpload"
  | "roomDocumentDelete"
  | "roomDocumentExcerptsGet"
  | "roomWorkflowRun"
  | "roomBriefsList"
  | "roomBriefCompile"
  | "roomBriefMarkdownGet"
  | "roomThesesList"
  | "roomThesisCreate"
  | "roomThesisUpdate"
  | "roomThesisDelete"
  | "roomCatalystsList"
  | "roomCatalystHeartbeatGet"
  | "roomCatalystHeartbeatUpdate";

type ExpectedApiPaths =
  | "/api/v1/health"
  | "/api/v1/diagnostics"
  | "/api/v1/mode"
  | "/api/v1/session/bootstrap"
  | "/api/v1/session/login"
  | "/api/v1/session/options"
  | "/api/v1/session/passkey/start"
  | "/api/v1/session/passkey/finish"
  | "/api/v1/session/recovery/request"
  | "/api/v1/session/recovery/complete"
  | "/api/v1/session/security"
  | "/api/v1/session/passkeys/register"
  | "/api/v1/session/passkeys/confirm"
  | "/api/v1/session/passkeys/remove"
  | "/api/v1/session/elevation/start"
  | "/api/v1/session/elevation/confirm"
  | "/api/v1/session/email/start"
  | "/api/v1/session/email/confirm"
  | "/api/v1/session/email/remove"
  | "/api/v1/access-requests"
  | "/api/v1/accounts/test-bed"
  | "/api/v1/accounts/requests"
  | "/api/v1/accounts/requests/approve"
  | "/api/v1/accounts/requests/decline"
  | "/api/v1/accounts/mail"
  | "/api/v1/accounts/invite"
  | "/api/v1/accounts/resend"
  | "/api/v1/invitations/email"
  | "/api/v1/session/logout"
  | "/api/v1/session/password"
  | "/api/v1/accounts"
  | "/api/v1/accounts/{principal_id}"
  | "/api/v1/invitations"
  | "/api/v1/session"
  | "/api/v1/room-list/events"
  | "/api/v1/rooms"
  | "/api/v1/rooms/{room_id}"
  | "/api/v1/rooms/{room_id}/archive"
  | "/api/v1/rooms/{room_id}/renew"
  | "/api/v1/rooms/{room_id}/promote"
  | "/api/v1/rooms/{room_id}/tombstone"
  | "/api/v1/rooms/{room_id}/snapshot"
  | "/api/v1/rooms/{room_id}/mandate"
  | "/api/v1/rooms/{room_id}/submissions"
  | "/api/v1/rooms/{room_id}/events"
  | "/api/v1/rooms/{room_id}/members"
  | "/api/v1/rooms/{room_id}/members/{principal_id}"
  | "/api/v1/rooms/{room_id}/invitations"
  | "/api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke"
  | "/api/v1/invitations/{invitation_id}"
  | "/api/v1/invitations/{invitation_id}/accept"
  | "/api/v1/rooms/{room_id}/messages/preview"
  | "/api/v1/rooms/{room_id}/messages"
  | "/api/v1/rooms/{room_id}/turns"
  | "/api/v1/rooms/{room_id}/turns/{turn_id}"
  | "/api/v1/rooms/{room_id}/turns/{turn_id}/cancel"
  | "/api/v1/rooms/{room_id}/runs/{run_id}/cancel"
  | "/api/v1/rooms/{room_id}/handoffs"
  | "/api/v1/rooms/{room_id}/mandate/versions"
  | "/api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief"
  | "/api/v1/rooms/{room_id}/search"
  | "/api/v1/rooms/{room_id}/pins"
  | "/api/v1/rooms/{room_id}/pins/{pin_id}"
  | "/api/v1/rooms/{room_id}/read-state"
  | "/api/v1/rooms/{room_id}/draft"
  | "/api/v1/rooms/{room_id}/presence"
  | "/api/v1/preferences"
  | "/api/v1/bots"
  | "/api/v1/bots/{bot_id}"
  | "/api/v1/rooms/{room_id}/runs"
  | "/api/v1/rooms/{room_id}/runs/{run_id}"
  | "/api/v1/tools"
  | "/api/v1/tools/{tool_id}/versions/{version}"
  | "/api/v1/rooms/{room_id}/tool-calls/{tool_call_id}"
  | "/api/v1/me/approvals"
  | "/api/v1/me/approvals/{approval_id}/decision"
  | "/api/v1/audit/events"
  | "/api/v1/me/services"
  | "/api/v1/me/services/{binding_id}"
  | "/api/v1/me/services/{binding_id}/revoke"
  | "/api/v1/me/disclosures"
  | "/api/v1/me/disclosures/{disclosure_id}/decide"
  | "/api/v1/memories"
  | "/api/v1/memories/suggestions"
  | "/api/v1/memories/suggestions/{suggestion_id}/decide"
  | "/api/v1/memories/{memory_id}"
  | "/api/v1/memories/{memory_id}/correct"
  | "/api/v1/me/exports"
  | "/api/v1/me/deletions"
  | "/api/v1/rooms/{room_id}/privacy-policy"
  | "/api/v1/portfolio/imports"
  | "/api/v1/portfolio/imports/latest"
  | "/api/v1/market/history"
  | "/api/v1/market/ticker"
  | "/api/v1/catalog"
  | "/api/v1/catalog/skills"
  | "/api/v1/catalog/skills/{id}"
  | "/api/v1/catalog/plugins"
  | "/api/v1/catalog/plugins/{id}"
  | "/api/v1/catalog/mcps"
  | "/api/v1/catalog/mcps/{id}"
  | "/api/v1/catalog/mcps/{id}/discover"
  | "/api/v1/bot-loadouts"
  | "/api/v1/bots/{bot_id}/loadout"
  | "/api/v1/bots/{bot_id}/heartbeat/pulse"
  | "/api/v1/voice/status"
  | "/api/v1/voice/transcribe"
  | "/api/v1/live/providers/status"
  | "/api/v1/market/compare"
  | "/api/v1/macro/yield-curve"
  | "/api/v1/portfolio/positions"
  | "/api/v1/rooms/{room_id}/chart-snapshots"
  | "/api/v1/rooms/{room_id}/documents"
  | "/api/v1/rooms/{room_id}/documents/{document_id}"
  | "/api/v1/rooms/{room_id}/documents/{document_id}/excerpts"
  | "/api/v1/rooms/{room_id}/workflows/run"
  | "/api/v1/rooms/{room_id}/briefs"
  | "/api/v1/rooms/{room_id}/briefs/{brief_id}/markdown"
  | "/api/v1/rooms/{room_id}/theses"
  | "/api/v1/rooms/{room_id}/theses/{thesis_id}"
  | "/api/v1/rooms/{room_id}/catalysts"
  | "/api/v1/rooms/{room_id}/catalyst-heartbeat";

type _ContractTypeAssertions = [
  AssertTrue<ExactType<keyof operations, ExpectedOperationIds>>,
  AssertTrue<ExactType<keyof paths, ExpectedApiPaths>>,
  AssertTrue<ExactType<Health, components["schemas"]["Health"]>>,
  AssertTrue<ExactType<Session, components["schemas"]["Session"]>>,
  AssertTrue<ExactType<RoomSnapshot, components["schemas"]["RoomSnapshot"]>>,
  AssertTrue<ExactType<SubmissionRequest, components["schemas"]["SubmissionRequest"]>>,
  AssertTrue<ExactType<SubmissionResult, components["schemas"]["SubmissionResult"]>>,
  AssertTrue<ExactType<Preferences, components["schemas"]["Preferences"]>>,
  AssertTrue<ExactType<PreferencesUpdate, components["schemas"]["PreferencesUpdate"]>>,
  AssertTrue<ExactType<Problem, components["schemas"]["Problem"]>>,
  AssertTrue<ExactType<ValidationProblem, components["schemas"]["ValidationProblem"]>>,
  AssertTrue<ExactType<Artifact, components["schemas"]["Artifact"]>>,
  AssertTrue<ExactType<RoomProfile, components["schemas"]["RoomSummary"]["profile"]>>,
  AssertTrue<ExactType<RoomRole, components["schemas"]["RoomSummary"]["role"]>>,
  AssertTrue<ExactType<keyof RoomSummary, keyof components["schemas"]["RoomSummary"]>>,
  AssertTrue<ExactType<keyof RoomList, keyof components["schemas"]["RoomList"]>>,
  AssertTrue<
    ExactType<
      keyof components["schemas"]["ServiceUpdateRequest"],
      | "expected_revision"
      | "account_label"
      | "granted_scopes"
      | "permitted_bot_ids"
      | "permitted_room_ids"
      | "processing_policy"
      | "expires_at"
      | "renew_binding"
      | "idempotency_key"
    >
  >,
  AssertTrue<
    ExactType<
      keyof components["schemas"]["MemoryUpdateRequest"],
      | "expected_revision"
      | "excluded_from_recall"
      | "expires_at"
      | "scope"
      | "room_id"
      | "bot_id"
      | "visibility"
      | "confirmation_status"
      | "idempotency_key"
    >
  >,
  AssertTrue<
    ExactType<
      keyof components["schemas"]["PortfolioImportRequest"],
      | "source_format"
      | "account_label"
      | "as_of"
      | "currency"
      | "holdings"
      | "holdings_csv"
      | "target_mix"
      | "watchlist"
      | "room_id"
      | "provider_binding_id"
      | "expected_revision"
      | "idempotency_key"
    >
  >,
  AssertTrue<
    ExactType<
      keyof components["schemas"]["ProviderHealthSummary"],
      | "provider_id"
      | "provider_kind"
      | "display_name"
      | "status"
      | "freshness_status"
      | "cache_status"
      | "read_only"
      | "configured"
      | "provider_binding_id"
      | "vault_ref"
      | "endpoint_kind"
      | "last_observation_at"
      | "last_success_at"
      | "checked_at"
      | "staleness_seconds"
      | "conflict_count"
      | "diagnostic_code"
      | "diagnostic_summary"
      | "license_class"
      | "redistribution_allowed"
      | "attribution_text"
      | "circuit_breaker_state"
      | "rate_limit_rpm"
      | "daily_quota_used"
      | "daily_quota_limit"
    >
  >,
];

const CONTRACT_TYPE_ASSERTIONS_OK: _ContractTypeAssertions[number] = true;
void CONTRACT_TYPE_ASSERTIONS_OK;

interface GeneratorRun {
  readonly status: number | null;
  readonly stdout: Buffer;
  readonly stderr: string;
}

function runOpenApiTypeScript(args: readonly string[], cwd: string): GeneratorRun {
  const result = spawnSync(process.execPath, [OPENAPI_TS_CLI, ...args], {
    cwd,
    encoding: "buffer",
    maxBuffer: 16 * 1024 * 1024,
  });
  if (result.error) {
    throw result.error;
  }
  return {
    status: result.status,
    stdout: result.stdout ?? Buffer.alloc(0),
    stderr: (result.stderr ?? Buffer.alloc(0)).toString("utf8"),
  };
}

function withTempDir<T>(callback: (dir: string) => T): T {
  const dir = mkdtempSync(join(tmpdir(), "terminalq-contract-drift-"));
  try {
    return callback(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

interface ParsedWorkflow {
  readonly activeLines: readonly string[];
  readonly jobs: ReadonlyMap<string, readonly string[]>;
}

function parseCiWorkflow(workflowText: string): ParsedWorkflow {
  const rawLines = workflowText.split(/\r?\n/u);
  const activeLines: string[] = [];
  const jobs = new Map<string, string[]>();

  let inJobs = false;
  let currentJob: string | null = null;
  let blockRunIndent: number | null = null;
  let blockRunLines: string[] = [];

  const flushBlockRun = (): void => {
    if (blockRunIndent !== null && currentJob !== null) {
      const command = blockRunLines.join("\n").trim();
      if (command.length > 0) {
        jobs.get(currentJob)?.push(command);
      }
    }
    blockRunIndent = null;
    blockRunLines = [];
  };

  for (const rawLine of rawLines) {
    const trimmed = rawLine.trim();
    const indent = rawLine.length - rawLine.trimStart().length;

    if (blockRunIndent !== null) {
      if (trimmed.length === 0 || indent > blockRunIndent) {
        blockRunLines.push(rawLine.slice(blockRunIndent + 1));
        continue;
      }
      flushBlockRun();
    }

    if (trimmed.length === 0 || trimmed.startsWith("#")) {
      continue;
    }

    const active = rawLine.replace(/\s+#.*$/u, "").trim();
    activeLines.push(active);

    if (indent === 0) {
      inJobs = active === "jobs:";
      currentJob = null;
      continue;
    }

    if (!inJobs) {
      continue;
    }

    if (indent === 2 && /^[A-Za-z0-9_-]+:\s*$/u.test(active)) {
      currentJob = active.slice(0, -1);
      jobs.set(currentJob, []);
      continue;
    }

    if (currentJob !== null) {
      const runMatch = /^(?:-\s+)?run:\s*(.*)$/u.exec(active);
      if (runMatch) {
        const value = (runMatch[1] ?? "").trim();
        if (YAML_BLOCK_SCALAR_HEADER.test(value)) {
          blockRunIndent = indent;
          blockRunLines = [];
        } else if (value.length > 0) {
          jobs.get(currentJob)?.push(value);
        }
      }
    }
  }

  flushBlockRun();
  return { activeLines, jobs };
}

interface ParsedSseFrame {
  readonly id?: string;
  readonly event: string;
  readonly data: Record<string, unknown>;
}

function parseSseTranscript(transcript: string): ParsedSseFrame[] {
  const frames: ParsedSseFrame[] = [];
  for (const rawBlock of transcript.trim().split(/\r?\n\r?\n/u)) {
    const lines = rawBlock
      .split(/\r?\n/u)
      .filter((line) => line.length > 0 && !line.startsWith(":"));
    if (lines.length === 0) {
      continue;
    }
    let id: string | undefined;
    let event: string | undefined;
    let dataLine: string | undefined;
    for (const line of lines) {
      if (line.startsWith("id: ")) {
        expect(id, `duplicate id line in SSE block:\n${rawBlock}`).toBeUndefined();
        id = line.slice(4);
      } else if (line.startsWith("event: ")) {
        expect(event, `duplicate event line in SSE block:\n${rawBlock}`).toBeUndefined();
        event = line.slice(7);
      } else if (line.startsWith("data: ")) {
        expect(dataLine, `duplicate data line in SSE block:\n${rawBlock}`).toBeUndefined();
        dataLine = line.slice(6);
      } else {
        throw new Error(`unexpected SSE line in block: ${line}`);
      }
    }
    expect(event, `missing event line in SSE block:\n${rawBlock}`).toBeDefined();
    expect(dataLine, `missing data line in SSE block:\n${rawBlock}`).toBeDefined();
    const parsedData: unknown = JSON.parse(dataLine!);
    expect(
      typeof parsedData === "object" && parsedData !== null && !Array.isArray(parsedData),
      `SSE data payload must be a JSON object:\n${rawBlock}`,
    ).toBe(true);
    frames.push({
      ...(id !== undefined ? { id } : {}),
      event: event!,
      data: parsedData as Record<string, unknown>,
    });
  }
  return frames;
}

describe("OpenAPI browser type generation and contract drift gates", () => {
  it("reads daily candles without converting prices and rejects mismatched or malformed history", () => {
    const raw = readFileSync(resolve(EXAMPLES_DIR, "market-history.json"), "utf8");
    const query = { symbol: "EXMP", range: "1mo" } as const;
    const chart = parseMarketHistory(raw, query);
    expect(chart.bars.map(bar => bar.close)).toEqual(["23.00", "22.00"]);
    expect(() => parseMarketHistory(raw, { ...query, range: "1y" })).toThrow(ApiPayloadError);
    for (const invalid of [
      raw.replace("EXMP", "OTHER"),
      raw.replace('"slot": 0', '"slot": 0, "slot": 0'),
      raw.replace('"slot": 1', '"slot": 1.00000000000000001'),
      raw.replace('"23.00"', '23.00'),
      raw.replace("2026-01-15", "2026-02-31"),
      raw.replace('"open_y": 7500', '"open_y": 10001'),
      raw.replace('"slot": 1', '"slot": 0'),
    ]) {
      expect(() => parseMarketHistory(invalid, query)).toThrow(ApiPayloadError);
    }
  });

  it("matches fresh regeneration from contracts/openapi.yaml byte-for-byte", () => {
    const committed = readFileSync(SCHEMA_PATH);
    const first = runOpenApiTypeScript(["../../contracts/openapi.yaml"], WEB_ROOT);
    const second = runOpenApiTypeScript(["../../contracts/openapi.yaml"], WEB_ROOT);

    expect(first.status, first.stderr).toBe(0);
    expect(second.status, second.stderr).toBe(0);
    expect(Buffer.compare(first.stdout, second.stdout)).toBe(0);
    expect(first.stdout.toString("utf8")).toBe(committed.toString("utf8"));
    expect(Buffer.compare(first.stdout, committed)).toBe(0);
  });

  it("passes openapi-typescript --check for the committed schema.d.ts", () => {
    const check = runOpenApiTypeScript(
      ["../../contracts/openapi.yaml", "--output", "src/api/schema.d.ts", "--check"],
      WEB_ROOT,
    );

    expect(check.status, check.stderr).toBe(0);
  });

  it("fails closed when generated types drift from contracts/openapi.yaml", () => {
    withTempDir((dir) => {
      const openapiText = readFileSync(OPENAPI_PATH, "utf8");
      const committedSchema = readFileSync(SCHEMA_PATH, "utf8");
      writeFileSync(join(dir, "openapi.yaml"), openapiText, "utf8");

      const mutatedSchema = committedSchema.replace(
        "participant_count: number;",
        "participant_count: string;",
      );
      expect(mutatedSchema).not.toBe(committedSchema);
      writeFileSync(join(dir, "drifted-field.d.ts"), mutatedSchema, "utf8");

      const fieldDriftCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "drifted-field.d.ts", "--check"],
        dir,
      );
      expect(fieldDriftCheck.status).not.toBe(0);
      expect(fieldDriftCheck.stderr).toMatch(/not up-to-date/i);

      writeFileSync(join(dir, "drifted-comment.d.ts"), `${committedSchema}\n// stale drift\n`, "utf8");
      const commentDriftCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "drifted-comment.d.ts", "--check"],
        dir,
      );
      expect(commentDriftCheck.status).not.toBe(0);
    });
  });

  it("fails closed when contracts/openapi.yaml changes without regenerating schema.d.ts", () => {
    withTempDir((dir) => {
      const openapiText = readFileSync(OPENAPI_PATH, "utf8");
      const committedSchema = readFileSync(SCHEMA_PATH, "utf8");
      const targetLine = "        contribution_count:";
      expect(openapiText).toContain(targetLine);
      const mutatedOpenapi = openapiText.replace(
        targetLine,
        "        drift_probe_field:\n          type: string\n          description: Unregenerated drift probe.\n" +
          targetLine,
      );
      expect(mutatedOpenapi).not.toBe(openapiText);

      writeFileSync(join(dir, "openapi.yaml"), mutatedOpenapi, "utf8");
      writeFileSync(join(dir, "schema.d.ts"), committedSchema, "utf8");

      const staleCheck = runOpenApiTypeScript(
        ["openapi.yaml", "--output", "schema.d.ts", "--check"],
        dir,
      );
      expect(staleCheck.status).not.toBe(0);

      const regenerated = runOpenApiTypeScript(["openapi.yaml"], dir);
      expect(regenerated.status, regenerated.stderr).toBe(0);
      const regeneratedText = regenerated.stdout.toString("utf8");
      expect(regeneratedText).toContain("drift_probe_field?: string;");
      expect(regeneratedText).not.toBe(committedSchema);
    });
  });

  it("fails closed when given an invalid OpenAPI specification", () => {
    withTempDir((dir) => {
      writeFileSync(join(dir, "invalid-openapi.yaml"), "openapi: 3.1.0\npaths: [\n", "utf8");
      const invalidRun = runOpenApiTypeScript(["invalid-openapi.yaml"], dir);

      expect(invalidRun.status).not.toBe(0);
    });
  });

  it("parses the golden rooms.json contract fixture through the typed API client", async () => {
    const goldenRoomsJson = readFileSync(ROOMS_EXAMPLE_PATH, "utf8");
    const client = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        new Response(goldenRoomsJson, {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    });

    const parsed: RoomList = await client.listRooms();
    expect(parsed.rooms.length).toBeGreaterThan(0);
    expect(parsed.rooms[0]?.room_id).toBe("room_night_wire");
  });

  it("accepts valid additive optional RoomSummary fields and rejects invalid optional values", async () => {
    const goldenRooms = JSON.parse(readFileSync(ROOMS_EXAMPLE_PATH, "utf8")) as {
      rooms: Array<Record<string, unknown>>;
    };
    const roomDetail = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "room-detail.json"), "utf8"),
    ) as components["schemas"]["RoomDetail"];
    const baseRoom = goldenRooms.rooms[0]!;

    const enrichedRoom = {
      ...baseRoom,
      room_kind: roomDetail.policy.room_kind,
      room_status: roomDetail.policy.room_status,
      room_role: roomDetail.room.room_role,
      purpose: roomDetail.room.purpose,
      reply_policy: roomDetail.policy.reply_policy,
      expires_at: roomDetail.policy.expires_at,
      archived_at: roomDetail.policy.archived_at,
      unread_counts: roomDetail.unread.unread_counts,
      execution_limits: roomDetail.policy.execution_limits,
    };

    const okClient = createApiClient({
      baseUrl: "http://127.0.0.1:7313/api/v1",
      fetchImplementation: async () =>
        new Response(
          JSON.stringify({
            rooms: [
              {
                ...enrichedRoom,
                // 300 astral characters = 600 UTF-16 code units, <= 500 Unicode scalars.
                purpose: "🔬".repeat(300),
              },
            ],
          }),
          {
            status: 200,
            headers: { "Content-Type": "application/json" },
          },
        ),
    });
    const parsed = await okClient.listRooms();
    expect(parsed.rooms[0]?.room_kind).toBe("persistent");
    expect(parsed.rooms[0]?.unread_counts?.unread_replies).toBe(1);
    expect(Array.from(parsed.rooms[0]?.purpose ?? "").length).toBe(300);

    const invalidCases: Array<{ readonly label: string; readonly body: string }> = [
      {
        label: "invalid room_kind",
        body: JSON.stringify({ rooms: [{ ...enrichedRoom, room_kind: "ephemeral" }] }),
      },
      {
        label: "purpose exceeding 500 Unicode scalars",
        body: JSON.stringify({ rooms: [{ ...enrichedRoom, purpose: "🔬".repeat(501) }] }),
      },
      {
        label: "coordinator_opt_in without coordinator_principal_id",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              reply_policy: {
                mode: "coordinator_opt_in",
                coordinator_principal_id: null,
                allow_broadcast: true,
                allow_handoffs: true,
              },
            },
          ],
        }),
      },
      {
        label: "explicit_only with non-null coordinator_principal_id",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              reply_policy: {
                mode: "explicit_only",
                coordinator_principal_id: "prn_wire_bot",
                allow_broadcast: true,
                allow_handoffs: true,
              },
            },
          ],
        }),
      },
      {
        label: "out-of-range execution_limits.max_bot_replies_per_message",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              execution_limits: {
                ...roomDetail.policy.execution_limits,
                max_bot_replies_per_message: 9,
              },
            },
          ],
        }),
      },
      {
        label: "unexpected nested key in reply_policy",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              reply_policy: { ...roomDetail.policy.reply_policy, extra: true },
            },
          ],
        }),
      },
      {
        label: "malformed coordinator_principal_id under coordinator_opt_in",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              reply_policy: {
                mode: "coordinator_opt_in",
                coordinator_principal_id: "INVALID",
                allow_broadcast: true,
                allow_handoffs: true,
              },
            },
          ],
        }),
      },
      {
        label: "invalid optional expires_at timestamp",
        body: JSON.stringify({
          rooms: [{ ...enrichedRoom, expires_at: "2026-01-15T14:30:00+02:00" }],
        }),
      },
      {
        label: "invalid optional archived_at timestamp",
        body: JSON.stringify({
          rooms: [{ ...enrichedRoom, archived_at: "not-a-timestamp" }],
        }),
      },
      {
        label: "negative unread_counts value",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              unread_counts: {
                ...roomDetail.unread.unread_counts,
                unread_replies: -1,
              },
            },
          ],
        }),
      },
      {
        label: "missing required key in unread_counts",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              unread_counts: {
                unread_replies: 1,
                unread_mentions: 0,
              },
            },
          ],
        }),
      },
      {
        label: "extra key in execution_limits",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              execution_limits: {
                ...roomDetail.policy.execution_limits,
                unexpected_limit: 1,
              },
            },
          ],
        }),
      },
      {
        label: "duplicate nested key in reply_policy",
        body: JSON.stringify({ rooms: [enrichedRoom] }).replace(
          '"allow_broadcast":true',
          '"allow_broadcast":true,"allow_broadcast":true',
        ),
      },
      {
        label: "extra key in unread_counts",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              unread_counts: {
                ...roomDetail.unread.unread_counts,
                unexpected_count: 0,
              },
            },
          ],
        }),
      },
      {
        label: "missing required key in execution_limits",
        body: JSON.stringify({
          rooms: [
            {
              ...enrichedRoom,
              execution_limits: {
                max_active_turns_per_bot: 1,
                max_bot_replies_per_message: 3,
                max_handoff_hops: 2,
                max_runs_per_turn: 6,
                max_tool_calls_per_turn: 16,
                token_budget: 32000,
              },
            },
          ],
        }),
      },
      {
        label: "duplicate nested key in unread_counts",
        body: JSON.stringify({ rooms: [enrichedRoom] }).replace(
          '"unread_replies":1',
          '"unread_replies":1,"unread_replies":1',
        ),
      },
      {
        label: "float-syntax integer lexeme in unread_counts",
        body: JSON.stringify({ rooms: [enrichedRoom] }).replace(
          '"unread_replies":1',
          '"unread_replies":1.0',
        ),
      },
      {
        label: "scientific-notation lexeme in execution_limits",
        body: JSON.stringify({ rooms: [enrichedRoom] }).replace(
          '"run_timeout_seconds":60',
          '"run_timeout_seconds":6e1',
        ),
      },
    ];
    for (const invalidCase of invalidCases) {
      const badClient = createApiClient({
        baseUrl: "http://127.0.0.1:7313/api/v1",
        fetchImplementation: async () =>
          new Response(invalidCase.body, {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
      });
      await expect(badClient.listRooms(), invalidCase.label).rejects.toBeInstanceOf(ApiPayloadError);
    }
  });

  it("fails closed when the golden rooms.json fixture drifts from the browser contract", async () => {
    const goldenRooms = JSON.parse(readFileSync(ROOMS_EXAMPLE_PATH, "utf8")) as {
      rooms: Array<Record<string, unknown>>;
    };
    const baseRoom = goldenRooms.rooms[0];
    expect(baseRoom).toBeDefined();

    const { contribution_count: _omitted, ...missingRequiredField } = baseRoom!;
    void _omitted;

    const driftedPayloads = [
      {
        label: "missing required field",
        body: JSON.stringify({ rooms: [missingRequiredField] }),
      },
      {
        label: "unexpected extra field",
        body: JSON.stringify({ rooms: [{ ...baseRoom, stale_extra_field: true }] }),
      },
      {
        label: "incompatible field type",
        body: JSON.stringify({ rooms: [{ ...baseRoom, revision: "7" }] }),
      },
    ];

    for (const driftCase of driftedPayloads) {
      const client = createApiClient({
        baseUrl: "http://127.0.0.1:7313/api/v1",
        fetchImplementation: async () =>
          new Response(driftCase.body, {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
      });

      await expect(client.listRooms(), driftCase.label).rejects.toBeInstanceOf(ApiPayloadError);
    }
  });

  it("keeps committed golden fixtures, SSE transcript, and traceability artifacts aligned with browser types", () => {
    for (const artifactPath of [
      OPENAPI_PATH,
      EVENTS_CONTRACT_PATH,
      V1_BASELINE_PATH,
      CONTRACT_MATRIX_PATH,
      TRACEABILITY_SCOPE_PATH,
    ]) {
      expect(existsSync(artifactPath), `missing contract artifact ${artifactPath}`).toBe(true);
    }

    const actualFixtures = readdirSync(EXAMPLES_DIR).sort();
    expect(actualFixtures).toEqual([...EXPECTED_GOLDEN_FIXTURES]);

    const contractMatrix = readFileSync(CONTRACT_MATRIX_PATH, "utf8");
    for (const fixtureName of EXPECTED_GOLDEN_FIXTURES) {
      expect(contractMatrix).toContain(`contracts/examples/${fixtureName}`);
    }

    const health = JSON.parse(readFileSync(resolve(EXAMPLES_DIR, "health.json"), "utf8")) as Health;
    const session = JSON.parse(readFileSync(resolve(EXAMPLES_DIR, "session.json"), "utf8")) as Session;
    const rooms = JSON.parse(readFileSync(resolve(EXAMPLES_DIR, "rooms.json"), "utf8")) as RoomList;
    const snapshot = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "room-snapshot.json"), "utf8"),
    ) as RoomSnapshot;
    const submission = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "submission.json"), "utf8"),
    ) as SubmissionResult;
    const preferences = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "preferences.json"), "utf8"),
    ) as Preferences;
    const problem = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "problem.json"), "utf8"),
    ) as ValidationProblem;
    const mandateUpdate = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "mandate-update.json"), "utf8"),
    ) as components["schemas"]["MandateUpdateResult"];
    const nightWireSnapshot = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "night-wire-snapshot.json"), "utf8"),
    ) as RoomSnapshot;
    const roomDetail = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "room-detail.json"), "utf8"),
    ) as components["schemas"]["RoomDetail"];
    const roomTurn = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "room-turn.json"), "utf8"),
    ) as components["schemas"]["RoomTurn"];
    const runtimeBots = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "runtime-bots.json"), "utf8"),
    ) as components["schemas"]["BotList"];
    const runtimeApprovals = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "runtime-approvals.json"), "utf8"),
    ) as components["schemas"]["ApprovalList"];
    const services = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "services.json"), "utf8"),
    ) as components["schemas"]["ServiceBindingList"];
    const memories = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "memories.json"), "utf8"),
    ) as components["schemas"]["MemoryList"];
    const portfolioImport = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "portfolio-import.json"), "utf8"),
    ) as components["schemas"]["PortfolioImportRecord"];
    const providerStatus = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "provider-status.json"), "utf8"),
    ) as components["schemas"]["LiveProvidersStatus"];
    const modeStatus = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "mode-status.json"), "utf8"),
    ) as components["schemas"]["ModeStatus"];
    const messagePreview = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "message-preview.json"), "utf8"),
    ) as components["schemas"]["RoomMessagePreviewResult"];
    const messageCreate = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "message-create.json"), "utf8"),
    ) as components["schemas"]["RoomMessageCreateResult"];
    const approvalDecision = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "approval-decision.json"), "utf8"),
    ) as components["schemas"]["ApprovalDecisionResult"];
    const compiledBrief = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "compiled-brief.json"), "utf8"),
    ) as components["schemas"]["CompiledBrief"];
    const thesisEntry = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "thesis-entry.json"), "utf8"),
    ) as components["schemas"]["ThesisEntry"];
    const catalysts = JSON.parse(
      readFileSync(resolve(EXAMPLES_DIR, "catalysts.json"), "utf8"),
    ) as components["schemas"]["RoomCatalystsResponse"];

    expect(compiledBrief.room_id).toBe(snapshot.room.room_id);
    expect(compiledBrief.redaction_mode).toBe("owner_private_excluded");
    expect(compiledBrief.markdown_url).toBe(
      `/api/v1/rooms/${compiledBrief.room_id}/briefs/${compiledBrief.brief_id}/markdown`,
    );
    const briefCitationIds = new Set(
      compiledBrief.cited_sources.map((source) => source.citation_id),
    );
    for (const row of compiledBrief.key_numbers) {
      if (row.citation_id !== null && row.citation_id !== undefined) {
        expect(briefCitationIds.has(row.citation_id)).toBe(true);
      }
    }
    expect(thesisEntry.room_id).toBe(snapshot.room.room_id);
    expect(thesisEntry.linked_brief_id).toBe(compiledBrief.brief_id);
    expect(thesisEntry.stance).toBe("hold");
    expect(thesisEntry.target_review_at.endsWith("Z")).toBe(true);
    expect(catalysts.room_id).toBe(snapshot.room.room_id);
    expect(catalysts.total).toBe(catalysts.items.length);
    const secCatalyst = catalysts.items.find((item) => item.category === "sec_filing_window");
    expect(secCatalyst?.confidence).toBe("estimated_from_filing_history");
    expect(secCatalyst?.scheduled_at.endsWith("Z")).toBe(true);

    expect(modeStatus.mode).toBe("synthetic");
    expect(modeStatus.synthetic).toBe(true);
    expect(messagePreview.room_id).toBe(snapshot.room.room_id);
    expect(messageCreate.contribution.room_id).toBe(snapshot.room.room_id);
    expect(approvalDecision.approval.status).toBe("consumed");

    expect(health.status).toBe("ok");
    expect(health.mode).toBe("synthetic");
    expect(session.principal.principal_id).toBe(preferences.principal_id);
    expect(preferences.last_selected_room_id).toBe(snapshot.room.room_id);

    const nightWireSummary = rooms.rooms.find((room) => room.room_id === snapshot.room.room_id);
    expect(nightWireSummary).toBeDefined();
    expect(nightWireSummary?.revision).toBe(snapshot.revision);
    expect(nightWireSummary?.participant_count).toBe(snapshot.counts.participants);
    expect(nightWireSummary?.contribution_count).toBe(snapshot.counts.contributions);

    expect(submission.room_id).toBe(snapshot.room.room_id);
    expect(submission.revision).toBe(snapshot.revision);
    expect(submission.submission_id).toBe(snapshot.filing?.submission_id);
    for (const artifactId of submission.artifact_ids) {
      expect(snapshot.artifacts.some((artifact) => artifact.artifact_id === artifactId)).toBe(true);
    }

    expect(problem.status).toBe(400);
    expect(problem.code).toBe("validation_error");
    expect(problem.errors.length).toBeGreaterThan(0);

    expect(mandateUpdate.changed).toBe(true);
    expect(mandateUpdate.rebrief_status).toBe("completed");
    expect(mandateUpdate.mandate.kind).toBe("mandate");
    expect(mandateUpdate.mandate.options?.risk_bands.length).toBeGreaterThan(0);
    expect(mandateUpdate.superseded_artifact_id).toBe("mandate_nw_0001");
    expect(mandateUpdate.briefing_artifact_id).toBe("brief_nw_0002");

    expect(nightWireSnapshot.room.profile).toBe("night_wire");
    expect(nightWireSnapshot.starters?.length).toBe(3);
    expect(nightWireSnapshot.counts.participants).toBe(nightWireSnapshot.participants.length);
    expect(nightWireSnapshot.counts.contributions).toBe(nightWireSnapshot.contributions.length);
    expect(nightWireSnapshot.counts.evidence_items).toBe(nightWireSnapshot.evidence.length);
    expect(nightWireSnapshot.filing?.starter_id).toBe("str_aapl_earnings");
    expect(nightWireSnapshot.filing?.convened_ms).toBe(69000);
    const nwBook = nightWireSnapshot.artifacts.find((artifact) => artifact.kind === "book");
    expect(nwBook?.kind === "book" ? nwBook.cap_status?.status : undefined).toBe("over");
    const nwLedger = nightWireSnapshot.artifacts.find((artifact) => artifact.kind === "ledger");
    expect(nwLedger?.kind === "ledger" ? nwLedger.entries : undefined).toEqual([]);
    expect(nwLedger?.kind === "ledger" ? nwLedger.conflict_count : undefined).toBe(1);
    const nwVerdict = nightWireSnapshot.artifacts.find((artifact) => artifact.kind === "verdict");
    expect(nwVerdict?.kind === "verdict" ? nwVerdict.stance_label : undefined).toBe("HOLD & TRIM");

    expect(roomDetail.room.room_id).toBe(snapshot.room.room_id);
    expect(roomDetail.room.revision).toBe(snapshot.revision);
    expect(roomDetail.room.created_at).toBe(snapshot.room.created_at);
    expect(roomDetail.watermark.event_seq).toBe(snapshot.watermark.event_seq);
    expect(roomDetail.unread.room_id).toBe(roomDetail.room.room_id);
    expect(roomDetail.policy.room_kind).toBe("persistent");
    expect(roomDetail.policy.room_status).toBe("active");
    expect(roomDetail.policy.reply_policy.mode).toBe("explicit_only");
    expect(roomDetail.members.map((member) => member.principal_id)).toEqual(
      snapshot.participants.map((participant) => participant.principal_id),
    );

    const snapshotMandate = snapshot.artifacts.find((artifact) => artifact.kind === "mandate");
    expect(roomTurn.room_id).toBe(snapshot.room.room_id);
    expect(roomTurn.status).toBe("complete");
    expect(roomTurn.mandate_version_id).toBe(snapshotMandate?.artifact_id);
    expect(
      snapshot.contributions.some((ctb) => ctb.contribution_id === roomTurn.trigger_contribution_id),
    ).toBe(true);
    expect(roomTurn.budget_usage.runs_used).toBe(roomTurn.runs.length);
    expect(roomTurn.runs.every((run) => run.turn_id === roomTurn.turn_id)).toBe(true);
    expect(roomTurn.runs.every((run) => run.input_cutoff_seq === roomTurn.input_cutoff_seq)).toBe(
      true,
    );
    expect(roomTurn.handoffs.length).toBe(1);
    expect(roomTurn.handoffs[0]?.parent_run_id).toBe(roomTurn.runs[0]?.run_id);
    expect(roomTurn.handoffs[0]?.child_run_id).toBe(roomTurn.runs[1]?.run_id);
    expect(roomTurn.missing_contributions).toEqual([]);

    expect(runtimeBots.room_id).toBe(snapshot.room.room_id);
    expect(runtimeBots.total).toBe(runtimeBots.items.length);
    expect(runtimeBots.items.length).toBe(2);
    const deskWireBot = runtimeBots.items.find((item) => item.bot_id === "bot_desk_wire");
    expect(deskWireBot?.principal_id).toBe("prn_wire_bot");
    expect(deskWireBot?.definition.processing_policy.default_destination.kind).toBe("local");
    expect(deskWireBot?.definition.processing_policy.paid_api_disabled_in_v1).toBe(true);
    expect(deskWireBot?.definition.declared_capabilities).toContain("inspect_portfolio");
    expect(deskWireBot?.effective_permissions?.denied_capabilities).toContain("inspect_portfolio");
    expect(deskWireBot?.effective_permissions?.room_id).toBe(snapshot.room.room_id);

    expect(runtimeApprovals.principal_id).toBe(session.principal.principal_id);
    expect(runtimeApprovals.total).toBe(runtimeApprovals.items.length);
    expect(runtimeApprovals.pending_count).toBe(
      runtimeApprovals.items.filter((item) => item.status === "pending").length,
    );
    expect(runtimeApprovals.items.every((item) => item.binding.max_uses === 1)).toBe(true);
    expect(runtimeApprovals.items.every((item) => item.room_id === snapshot.room.room_id)).toBe(
      true,
    );
    expect(runtimeApprovals.items[0]?.run_id).toBe(roomTurn.runs[0]?.run_id);
    expect(runtimeApprovals.items[0]?.status).toBe("consumed");
    expect(runtimeApprovals.items[0]?.uses_consumed).toBe(1);
    expect(runtimeApprovals.items[0]?.decision?.authorizer_principal_id).toBe(
      session.principal.principal_id,
    );
    expect(runtimeApprovals.items[1]?.run_id).toBe(roomTurn.runs[1]?.run_id);
    expect(runtimeApprovals.items[1]?.status).toBe("pending");
    expect(runtimeApprovals.items[1]?.uses_consumed).toBe(0);
    expect(runtimeApprovals.items[1]?.decision).toBeUndefined();

    expect(services.principal_id).toBe(session.principal.principal_id);
    expect(services.total).toBe(services.items.length);
    expect(services.items.length).toBe(3);
    expect(services.items.every((item) => item.read_only === true)).toBe(true);
    expect(services.items.every((item) => item.vault_ref.startsWith("vlt_"))).toBe(true);
    expect(
      services.items.every(
        (item) => item.processing_policy.paid_api_disabled_in_v1 === true,
      ),
    ).toBe(true);
    const portfolioBinding = services.items.find(
      (item) => item.binding_id === "bnd_portfolio_001",
    );
    expect(portfolioBinding?.permitted_bot_ids).toEqual(["bot_risk_desk"]);
    expect(portfolioBinding?.permitted_room_ids).toEqual([snapshot.room.room_id]);
    const watchlistBinding = services.items.find(
      (item) => item.binding_id === "bnd_watchlist_001",
    );
    expect(watchlistBinding?.permitted_bot_ids).toEqual([]);
    expect(watchlistBinding?.permitted_room_ids).toEqual([]);
    const marketBinding = services.items.find((item) => item.binding_id === "bnd_market_001");
    expect(marketBinding?.status).toBe("unavailable");
    expect(marketBinding?.vault_status).toBe("unavailable");

    expect(memories.principal_id).toBe(session.principal.principal_id);
    expect(memories.total).toBe(memories.items.length);
    expect(memories.items.length).toBe(4);
    expect(new Set(memories.items.map((item) => item.scope))).toEqual(
      new Set(["user_private", "user_bot", "room_shared", "room_bot"]),
    );
    const correctedPref = memories.items.find((item) => item.memory_id === "mem_pref_0002");
    expect(correctedPref?.version).toBe(2);
    expect(correctedPref?.supersedes_memory_id).toBe("mem_pref_0001");
    expect(correctedPref?.confirmation_status).toBe("confirmed");
    const inferredBotMem = memories.items.find((item) => item.memory_id === "mem_rbot_0001");
    expect(inferredBotMem?.confirmation_status).toBe("inferred");
    expect(inferredBotMem?.room_id).toBe(snapshot.room.room_id);
    expect(inferredBotMem?.bot_id).toBe("bot_risk_desk");

    expect(portfolioImport.owner_principal_id).toBe(session.principal.principal_id);
    expect(portfolioImport.mode).toBe("live");
    expect(portfolioImport.read_only).toBe(true);
    expect(portfolioImport.auto_granted_bot_count).toBe(0);
    expect(portfolioImport.vault_ref.startsWith("vlt_")).toBe(true);
    expect(portfolioImport.holding_count).toBe(portfolioImport.holdings.length);
    expect(portfolioImport.cap_eligible_count).toBe(
      portfolioImport.holdings.filter((holding) => holding.cap_eligible).length,
    );
    expect(portfolioImport.watchlist_count).toBe(portfolioImport.watchlist_symbols.length);
    expect(portfolioImport.cap_status.status).toBe("over");

    expect(providerStatus.mode).toBe("live");
    expect(providerStatus.synthetic_fallback_allowed).toBe(false);
    expect(providerStatus.paid_api_disabled).toBe(true);
    expect(providerStatus.portfolio_configured).toBe(true);
    expect(providerStatus.providers.every((provider) => provider.read_only === true)).toBe(true);
    expect(providerStatus.conflict_count).toBe(
      providerStatus.providers.reduce((sum, provider) => sum + (provider.conflict_count ?? 0), 0),
    );
    const secProvider = providerStatus.providers.find((provider) => provider.provider_id === "sec_edgar");
    expect(secProvider?.status).toBe("stale");
    expect(secProvider?.freshness_status).toBe("stale");

    const sseFrames = parseSseTranscript(
      readFileSync(resolve(EXAMPLES_DIR, "events.stream.txt"), "utf8"),
    );
    const durableFrames = sseFrames.filter((frame) =>
      (DURABLE_SSE_EVENT_TYPES as readonly string[]).includes(frame.event),
    );
    const controlFrames = sseFrames.filter(
      (frame) => frame.event === "heartbeat" || frame.event === "reset",
    );

    expect(durableFrames.length + controlFrames.length).toBe(sseFrames.length);
    for (const expectedEventType of DURABLE_SSE_EVENT_TYPES) {
      expect(durableFrames.some((frame) => frame.event === expectedEventType)).toBe(true);
    }
    expect(controlFrames.some((frame) => frame.event === "heartbeat")).toBe(true);
    expect(controlFrames.some((frame) => frame.event === "reset")).toBe(true);

    let previousSeq = 0;
    for (const frame of durableFrames) {
      const event = frame.data as unknown as RoomEvent;
      expect(frame.id).toBe(String(event.room_seq));
      expect(event.event_type).toBe(frame.event);
      expect(event.room_id).toBe(snapshot.room.room_id);
      expect(event.room_seq).toBeGreaterThan(previousSeq);
      previousSeq = event.room_seq;
    }
    expect(previousSeq).toBe(snapshot.watermark.event_seq);

    // Cross-fixture coherence: roomDetail.unread.last_read_seq aligns with reading_position_contribution_id.
    const readingPosFrame = durableFrames.find(
      (frame) =>
        frame.event === "contribution.created" &&
        (frame.data as unknown as RoomEvent).entity_id ===
          roomDetail.unread.reading_position_contribution_id,
    );
    expect(readingPosFrame?.id).toBe(String(roomDetail.unread.last_read_seq));
    const unreadContributionFrames = durableFrames.filter(
      (frame) =>
        frame.event === "contribution.created" &&
        Number(frame.id) > roomDetail.unread.last_read_seq,
    );
    expect(unreadContributionFrames.length).toBe(roomDetail.unread.unread_counts.unread_replies);

    // Cross-fixture timestamp monotonicity: cutoff event <= turn created <= run start <= output <= settled.
    const cutoffFrame = durableFrames.find(
      (frame) => frame.id === String(roomTurn.input_cutoff_seq),
    );
    expect(cutoffFrame).toBeDefined();
    const cutoffAt = Date.parse((cutoffFrame!.data as unknown as RoomEvent).occurred_at);
    const turnCreatedAt = Date.parse(roomTurn.created_at);
    const turnSettledAt = Date.parse(roomTurn.settled_at ?? "");
    expect(cutoffAt).toBeLessThanOrEqual(turnCreatedAt);
    expect(turnSettledAt).toBeGreaterThanOrEqual(turnCreatedAt);
    expect(turnSettledAt - turnCreatedAt).toBe(roomTurn.budget_usage.elapsed_ms);
    for (const run of roomTurn.runs) {
      const startedAt = Date.parse(run.started_at ?? "");
      const completedAt = Date.parse(run.completed_at ?? "");
      expect(startedAt).toBeGreaterThanOrEqual(turnCreatedAt);
      expect(completedAt).toBeGreaterThanOrEqual(startedAt);
      expect(completedAt).toBeLessThanOrEqual(turnSettledAt);
      const outputContribution = snapshot.contributions.find(
        (ctb) => ctb.contribution_id === run.contribution_id,
      );
      expect(outputContribution).toBeDefined();
      expect(completedAt).toBeGreaterThanOrEqual(Date.parse(outputContribution!.created_at));
    }

    for (const frame of controlFrames) {
      expect(frame.id).toBeUndefined();
      if (frame.event === "heartbeat") {
        expect(frame.data.room_id).toBe(snapshot.room.room_id);
        expect(typeof frame.data.at).toBe("string");
      } else {
        expect(frame.data.required).toBe(true);
        expect(frame.data.snapshot_url).toBe(`/api/v1/rooms/${snapshot.room.room_id}/snapshot`);
      }
    }
  });

  it("wires package scripts and CI workflow to fail closed on contract, compatibility, fixture, type, provenance, and traceability drift", () => {
    const packageManifest = JSON.parse(readFileSync(PACKAGE_JSON_PATH, "utf8")) as {
      scripts?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const scripts = packageManifest.scripts ?? {};
    expect(packageManifest.devDependencies?.["openapi-typescript"]).toMatch(/^\d+\.\d+\.\d+$/);
    expect(scripts["pregenerate:types"]).toBe("npm run prepare:deps");
    expect(scripts["generate:types"]).toBe(
      "openapi-typescript ../../contracts/openapi.yaml --output src/api/schema.d.ts",
    );
    expect(scripts["precheck:types"]).toBe("npm run prepare:deps");
    expect(scripts["check:types"]).toBe(
      "openapi-typescript ../../contracts/openapi.yaml --output src/api/schema.d.ts --check",
    );
    expect(scripts["pretypecheck"]).toBe("npm run prepare:deps");
    expect(scripts["pretest"]).toBe("npm run prepare:deps");

    const workflow = parseCiWorkflow(readFileSync(CI_WORKFLOW_PATH, "utf8"));

    expect(workflow.activeLines).toContain("push:");
    expect(workflow.activeLines).toContain("pull_request:");
    expect(workflow.activeLines.some((line) => /^(?:-\s+)?continue-on-error\s*:/iu.test(line))).toBe(
      false,
    );

    expect("./scripts/validate-contracts || :").toMatch(EXIT_SUPPRESSION_PATTERN);
    expect("./scripts/validate-contracts || true").toMatch(EXIT_SUPPRESSION_PATTERN);
    expect("./scripts/validate-contracts; :").toMatch(EXIT_SUPPRESSION_PATTERN);
    expect("./scripts/validate-contracts; true").toMatch(EXIT_SUPPRESSION_PATTERN);
    expect("set +e\n./scripts/validate-contracts").toMatch(EXIT_SUPPRESSION_PATTERN);

    const allRunCommands = [...workflow.jobs.values()].flat();
    for (const command of allRunCommands) {
      expect(command).not.toMatch(EXIT_SUPPRESSION_PATTERN);
    }

    const contractJobCommands = workflow.jobs.get("contracts") ?? [];
    for (const scriptCommand of REQUIRED_CONTRACT_SCRIPTS) {
      expect(contractJobCommands).toContain(scriptCommand);
      const scriptPath = resolve(REPO_ROOT, scriptCommand.replace(/^\.\//u, ""));
      expect(existsSync(scriptPath), `missing CI gate script ${scriptCommand}`).toBe(true);
      if (process.platform !== "win32") {
        expect(statSync(scriptPath).mode & 0o111, `non-executable ${scriptCommand}`).not.toBe(0);
      }
    }

    const rustJobCommands = workflow.jobs.get("rust") ?? [];
    expect(rustJobCommands).toContain("cargo test --locked --workspace");

    const webJobCommands = workflow.jobs.get("web") ?? [];
    expect(webJobCommands).toContain("npm --prefix apps/web run check:types");
    expect(webJobCommands).toContain("npm --prefix apps/web run typecheck");
    expect(webJobCommands).toContain("npm --prefix apps/web test");
    expect(webJobCommands).toContain("npm --prefix apps/web run build");
    expect(webJobCommands).toContain("npm --prefix apps/web audit --audit-level=low");
  });

  it("accepts additive Night Wire v2 snapshot fields and rejects malformed optional values", () => {
    const rawSnapshot = readFileSync(resolve(EXAMPLES_DIR, "night-wire-snapshot.json"), "utf8");
    const parsed = parseNightWireSnapshotText(rawSnapshot, "room_night_wire");
    expect(parsed.thread_summaries?.length).toBe(1);
    expect(parsed.thread_summaries?.[0]?.default_collapsed).toBe(true);
    expect(parsed.pins?.length).toBe(1);
    expect(parsed.pins?.[0]?.summary_pill).toContain("PINNED");
    expect(parsed.starters?.[0]?.action_mode).toBe("submit");
    expect(
      parsed.contributions.some((contribution) => contribution.in_collapsed_thread === true),
    ).toBe(true);

    const base = JSON.parse(rawSnapshot) as Record<string, unknown>;
    const starters = base.starters as Array<Record<string, unknown>>;
    const threadSummaries = base.thread_summaries as Array<Record<string, unknown>>;

    const invalidCases: Array<{ readonly label: string; readonly payload: string }> = [
      {
        label: "unknown starter action_mode",
        payload: JSON.stringify({
          ...base,
          starters: [{ ...starters[0], action_mode: "auto_run" }, ...starters.slice(1)],
        }),
      },
      {
        label: "unexpected extra key in thread_summaries",
        payload: JSON.stringify({
          ...base,
          thread_summaries: [{ ...threadSummaries[0], unexpected_key: true }],
        }),
      },
      {
        label: "negative reply_count in thread_summaries",
        payload: JSON.stringify({
          ...base,
          thread_summaries: [{ ...threadSummaries[0], reply_count: -1 }],
        }),
      },
    ];

    for (const invalidCase of invalidCases) {
      expect(
        () => parseNightWireSnapshotText(invalidCase.payload, "room_night_wire"),
        invalidCase.label,
      ).toThrow(ApiPayloadError);
    }
  });
});
