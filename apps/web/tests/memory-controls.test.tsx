import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import goldenMemories from "../../../contracts/examples/memories.json";
import roomSnapshot from "../../../contracts/examples/room-snapshot.json";
import { App } from "../src/App";
import { ApiPayloadError } from "../src/api/client";
import {
  createMemoryPrivacyClient,
  type DeletionStatusList,
  type DeletionStatusRecord,
  type MemoryCitation,
  type MemoryCorrectionResult,
  type MemoryForgetResult,
  type MemoryItem,
  type MemoryList,
  type MemorySuggestion,
  type MemorySuggestionDecisionResult,
  type MemorySuggestionList,
  type PrivacyExport,
  type RoomDetail,
  type RoomPrivacyPolicy,
} from "../src/api/memoryPrivacy";
import { RoomConflictProblemError } from "../src/api/rooms";
import { PrivacyConflictProblemError } from "../src/api/servicesPrivacy";
import {
  DeletionStatusPanel,
  type PanelDeletionStatusRecord,
  type PanelMemoryForgetReceipt,
} from "../src/components/DeletionStatusPanel";
import {
  MemoryCitationChip,
  MemoryPanel,
  type PanelMemoryCitation,
  type PanelMemoryItem,
  type PanelMemorySuggestion,
  type PanelPrivacyExport,
  type PanelRoomPrivacyPolicy,
} from "../src/components/MemoryPanel";
import { useMemoryControls } from "../src/hooks/useMemoryControls";

const WEB_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const TOKENS_CSS_PATH = resolve(WEB_ROOT, "src/nightwire/tokens.css");

// Compile-time parity check: OpenAPI-generated types remain directly assignable to component props.
type AssertAssignable<To, From extends To> = [To, From];
type ContractComponentParity = readonly [
  AssertAssignable<PanelMemoryItem, MemoryItem>,
  AssertAssignable<PanelMemoryCitation, MemoryCitation>,
  AssertAssignable<PanelMemorySuggestion, MemorySuggestion>,
  AssertAssignable<PanelRoomPrivacyPolicy, RoomPrivacyPolicy>,
  AssertAssignable<PanelPrivacyExport, PrivacyExport>,
  AssertAssignable<PanelDeletionStatusRecord, DeletionStatusRecord>,
  AssertAssignable<PanelMemoryForgetReceipt, MemoryForgetResult>,
];
const CONTRACT_COMPONENT_PARITY: ContractComponentParity | null = null;
void CONTRACT_COMPONENT_PARITY;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const TARGET_DIGEST = "c".repeat(64);

function makeMemoryItem(overrides: Partial<MemoryItem> = {}): MemoryItem {
  return {
    memory_id: "mem_pref_0002",
    owner_principal_id: "prn_owner_demo",
    subject: "Single-name concentration cap preference",
    content: "Maintain single-name synthetic exposure at or below 12% unless explicitly overridden.",
    scope: "user_private",
    visibility: "owner_private",
    author_principal_id: "prn_owner_demo",
    origin_evidence_ref: "evd_filing_001",
    capture_method: "user_correction",
    confidence: 1.0,
    confirmation_status: "confirmed",
    status: "active",
    excluded_from_recall: false,
    version: 2,
    revision: 1,
    policy_version: 2,
    supersedes_memory_id: "mem_pref_0001",
    superseded_by_memory_id: null,
    room_id: null,
    bot_id: null,
    recall_count: 3,
    expires_at: null,
    created_at: "2026-12-20T14:15:00Z",
    updated_at: "2026-12-20T14:15:00Z",
    ...overrides,
  };
}

function makeMemorySuggestion(overrides: Partial<MemorySuggestion> = {}): MemorySuggestion {
  return {
    suggestion_id: "sug_demo_01",
    owner_principal_id: "prn_owner_demo",
    proposing_bot_id: "bot_risk_desk",
    proposing_bot_display_name: "Risk Desk Bot",
    room_id: "room_night_wire",
    source_run_id: "run_demo_01",
    origin_evidence_ref: "ctb_0003",
    proposed_subject: "Quarterly liquidity floor",
    proposed_content: "Flag synthetic positions with fewer than 5 sessions of estimated liquidity.",
    proposed_scope: "room_bot",
    confidence: 0.82,
    status: "pending",
    revision: 1,
    created_memory_id: null,
    expires_at: "2026-12-28T12:00:00Z",
    created_at: "2026-12-26T06:00:00Z",
    updated_at: "2026-12-26T06:00:00Z",
    ...overrides,
  };
}

function makeRoomPrivacyPolicy(overrides: Partial<RoomPrivacyPolicy> = {}): RoomPrivacyPolicy {
  return {
    room_id: "room_night_wire",
    room_kind: "persistent",
    policy_version: 2,
    memory_capture_mode: "suggest_only",
    memory_recall_enabled: true,
    allow_service_invocations: true,
    allowed_service_providers: ["portfolio", "market_data"],
    default_disclosure_requires_approval: true,
    local_only_processing: true,
    paid_ai_disabled_in_v1: true,
    updated_by_principal_id: "prn_owner_demo",
    updated_at: "2026-12-26T06:00:00Z",
    ...overrides,
  };
}

function makeTemporaryRoomPolicy(overrides: Partial<RoomPrivacyPolicy> = {}): RoomPrivacyPolicy {
  return {
    room_id: "room_temp_01",
    room_kind: "temporary",
    policy_version: 1,
    memory_capture_mode: "disabled",
    memory_recall_enabled: true,
    allow_service_invocations: false,
    allowed_service_providers: [],
    default_disclosure_requires_approval: true,
    local_only_processing: true,
    paid_ai_disabled_in_v1: true,
    temporary_room_rules: {
      default_ttl_hours: 24,
      renewable: true,
      excluded_from_backups: true,
      purge_target_minutes: 60,
      tombstone_retained: true,
      survival_notice:
        "Temporary room messages and artifacts expire after 24h and are excluded from rolling backups; only explicitly promoted content or saved memories survive.",
    },
    updated_by_principal_id: "prn_owner_demo",
    updated_at: "2026-12-26T06:00:00Z",
    ...overrides,
  };
}

function makeDeletionRecord(
  overrides: Partial<DeletionStatusRecord> = {},
): DeletionStatusRecord {
  return {
    deletion_id: "del_mem_0001",
    owner_principal_id: "prn_owner_demo",
    target_kind: "saved_memory",
    target_id_digest: TARGET_DIGEST,
    status: "in_progress",
    immediately_unavailable: true,
    conversation_history_unaffected: true,
    surfaces: [
      { surface: "primary_store", status: "purged", updated_at: "2026-12-26T06:05:00Z" },
      { surface: "fts5_index", status: "purged", updated_at: "2026-12-26T06:05:01Z" },
      { surface: "embeddings", status: "not_applicable", updated_at: "2026-12-26T06:05:01Z" },
      { surface: "summaries", status: "pending", updated_at: "2026-12-26T06:05:01Z" },
      { surface: "caches", status: "purged", updated_at: "2026-12-26T06:05:02Z" },
      { surface: "derived_artifacts", status: "pending", updated_at: "2026-12-26T06:05:02Z" },
      { surface: "replay_payloads", status: "purged", updated_at: "2026-12-26T06:05:02Z" },
    ],
    purge_target_seconds: 3600,
    backup_retention_days: 14,
    backup_retention_notice:
      "Encrypted local backups age out over 14 days and reconcile this deletion journal before restore.",
    revision: 1,
    requested_at: "2026-12-26T06:05:00Z",
    completed_at: null,
    ...overrides,
  };
}

function jsonResponse(body: unknown, status = 200, contentType = "application/json"): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": contentType,
      "Cache-Control": "no-store",
    },
  });
}

function makePrivacyConflictResponse(
  code: "stale_revision" | "approval_invalidated" | "conflicting_idempotency_key" | "policy_changed",
  instance = "/api/v1/memories/mem_pref_0002",
): Response {
  return jsonResponse(
    {
      type: "https://terminalq.local/problems/privacy-conflict",
      title: "Conflict",
      status: 409,
      detail: "The privacy operation could not be completed because of a conflict.",
      code,
      instance,
    },
    409,
    "application/problem+json",
  );
}

describe("memoryPrivacy API client", () => {
  it("parses golden memories.json fixture with credentials same-origin and cache no-store", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      expect(init?.credentials).toBe("same-origin");
      expect(init?.cache).toBe("no-store");
      return jsonResponse(goldenMemories, 200);
    });

    const client = createMemoryPrivacyClient({ fetchImplementation: fetchMock });
    const list = await client.listMemories({ include_superseded: true, include_excluded: true });
    expect(list.items).toHaveLength(4);
    expect(list.items.map((item) => item.scope)).toEqual([
      "user_private",
      "user_bot",
      "room_shared",
      "room_bot",
    ]);
  });

  it("enforces strict OpenAPI invariants for 4-scope room_id/bot_id, exports, temporary rooms, and credential leaks", async () => {
    // 1. user_private with non-null room_id fails closed
    const badScopeItem = makeMemoryItem({ scope: "user_private", room_id: "room_night_wire" });
    const badScopeClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () => jsonResponse(badScopeItem, 200)),
    });
    await expect(badScopeClient.getMemory("mem_pref_0002")).rejects.toBeInstanceOf(ApiPayloadError);

    // 2. json_with_markdown export with null markdown_companion fails closed
    const badExportClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () =>
        jsonResponse(
          {
            export_id: "exp_demo_01",
            schema_version: "1.0",
            owner_principal_id: "prn_owner_demo",
            format: "json_with_markdown",
            exported_at: "2026-12-26T06:10:00Z",
            memory_count: 0,
            items: [],
            lineage: [],
            markdown_companion: null,
            excluded_forgotten_count: 0,
            vault_values_excluded: true,
          },
          200,
        ),
      ),
    });
    await expect(
      badExportClient.exportMemories({ format: "json_with_markdown" }),
    ).rejects.toBeInstanceOf(ApiPayloadError);

    // 3. temporary room policy missing temporary_room_rules fails closed
    const badTempPolicyClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () =>
        jsonResponse(makeRoomPrivacyPolicy({ room_kind: "temporary" }), 200),
      ),
    });
    await expect(
      badTempPolicyClient.getRoomPrivacyPolicy("room_temp_01"),
    ).rejects.toBeInstanceOf(ApiPayloadError);

    // 4. Credential-shaped key leak fails closed
    const leakClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () =>
        jsonResponse({ ...makeMemoryItem(), access_key: "leaked" }, 200),
      ),
    });
    await expect(leakClient.getMemory("mem_pref_0002")).rejects.toBeInstanceOf(ApiPayloadError);

    // 5. HTTP 409 PrivacyConflictProblem parses cleanly
    const conflictClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () => makePrivacyConflictResponse("stale_revision")),
    });
    await expect(
      conflictClient.updateMemory("mem_pref_0002", {
        expected_revision: 1,
        excluded_from_recall: true,
      }),
    ).rejects.toBeInstanceOf(PrivacyConflictProblemError);

    // 6. Malformed nested RoomDetail from promoteRoom/renewRoom fails closed (F1)
    const malformedRoomDetailClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () =>
        jsonResponse(
          {
            room: { room_id: "room_temp_01", title: "Temp", revision: 2 },
            policy: { room_kind: "persistent", expires_at: null },
            members: [{ bad: true }],
            watermark: {},
            unread: {},
            updated_at: "2026-12-26T06:00:00Z",
          },
          200,
        ),
      ),
    });
    await expect(
      malformedRoomDetailClient.promoteRoom("room_temp_01", {
        confirm_promotion: true,
        expected_revision: 1,
      }),
    ).rejects.toBeInstanceOf(ApiPayloadError);

    // 7. HTTP 409 RoomConflictProblem on promoteRoom/renewRoom parses into RoomConflictProblemError (F2)
    const roomConflictClient = createMemoryPrivacyClient({
      fetchImplementation: vi.fn(async () =>
        jsonResponse(
          {
            type: "https://terminalq.local/problems/room-conflict",
            title: "Conflict",
            status: 409,
            detail: "The room operation could not be completed because of a conflict.",
            code: "room_expired",
            instance: "/api/v1/rooms/room_temp_01/promote",
          },
          409,
          "application/problem+json",
        ),
      ),
    });
    await expect(
      roomConflictClient.promoteRoom("room_temp_01", {
        confirm_promotion: true,
        expected_revision: 1,
      }),
    ).rejects.toBeInstanceOf(RoomConflictProblemError);
  });

  it("surfaces RoomConflict HTTP 409 on temporary-room promote/renew into roomLifecycleConflict recovery (F2)", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (url.includes("/memories/suggestions") && method === "GET") {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          next_cursor: null,
          total: 0,
        });
      }
      if (url.includes("/memories") && method === "GET") {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          policy_version: 1,
          next_cursor: null,
          total: 0,
        });
      }
      if (url.includes("/me/deletions") && method === "GET") {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          outstanding_count: 0,
          completed_count: 0,
          backup_retention_days: 14,
          backup_retention_notice: "Encrypted backups age out over 14 days.",
          next_cursor: null,
          total: 0,
        });
      }
      if (url.endsWith("/rooms/room_temp_01/privacy-policy") && method === "GET") {
        return jsonResponse(makeTemporaryRoomPolicy(), 200);
      }
      if (url.endsWith("/rooms/room_temp_01/renew") && method === "POST") {
        return jsonResponse(
          {
            type: "https://terminalq.local/problems/room-conflict",
            title: "Conflict",
            status: 409,
            detail: "The room operation could not be completed because of a conflict.",
            code: "room_expired",
            instance: "/api/v1/rooms/room_temp_01/renew",
          },
          409,
          "application/problem+json",
        );
      }
      return new Response("Not Found", { status: 404 });
    });

    interface TempHarnessViewProps {
      readonly state: ReturnType<typeof useMemoryControls>;
    }

    function TempHarnessView({ state }: TempHarnessViewProps) {
      return (
        <DeletionStatusPanel
          deletions={state.deletions}
          roomPolicy={state.roomPrivacyPolicy}
          roomRevision={2}
          roomLifecycleConflict={state.roomLifecycleConflict}
          errorMessage={state.error?.detail ?? null}
          onRenewTemporaryRoom={state.renewTemporaryRoom}
          onRefreshRoomPolicy={state.refreshPolicy}
        />
      );
    }

    function TempHarness() {
      const state = useMemoryControls({
        roomId: "room_temp_01",
        fetchImplementation: fetchMock,
      });
      return <TempHarnessView state={state} />;
    }

    render(<TempHarness />);

    const renewBtn = await screen.findByRole("button", { name: "Extend 24h" });
    fireEvent.click(renewBtn);

    await waitFor(() => {
      const alert = screen.getByRole("alert");
      expect(alert.textContent).toMatch(/HTTP 409 · room_expired/i);
    });
    const refreshBtn = screen.getByRole("button", { name: "Refresh room policy" });
    expect(document.activeElement).toBe(refreshBtn);

    fireEvent.click(refreshBtn);
    await waitFor(() => {
      expect(screen.queryByRole("alert")).toBeNull();
    });
  });
});

describe("useMemoryControls hook + MemoryPanel end-to-end workflows", () => {
  it("supports policy display, context distinction, suggestions, explicit save, lineage, exclude, correct, export, forget, and 409 conflict recovery", async () => {
    const v1Item = makeMemoryItem({
      memory_id: "mem_pref_0001",
      subject: "Single-name concentration cap preference",
      content: "Keep single-name exposure under 15%.",
      version: 1,
      status: "superseded",
      supersedes_memory_id: null,
      superseded_by_memory_id: "mem_pref_0002",
      capture_method: "explicit_user_save",
    });
    let memoriesStore: MemoryItem[] = [
      makeMemoryItem(),
      v1Item,
      makeMemoryItem({
        memory_id: "mem_rbot_0001",
        subject: "Risk Desk liquidity threshold",
        content: "Highlight holdings under 5 trading sessions of liquidity.",
        scope: "room_bot",
        visibility: "room_shared",
        room_id: "room_night_wire",
        bot_id: "bot_risk_desk",
        capture_method: "bot_inferred",
        confirmation_status: "inferred",
        confidence: 0.78,
        version: 1,
        supersedes_memory_id: null,
      }),
    ];
    let suggestionsStore: MemorySuggestion[] = [makeMemorySuggestion()];
    let deletionsStore: DeletionStatusRecord[] = [makeDeletionRecord()];
    let policyStore: RoomPrivacyPolicy = makeRoomPrivacyPolicy();
    let triggerCorrectConflict = true;

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";

      if (url.includes("/memories/suggestions") && method === "GET") {
        const list: MemorySuggestionList = {
          principal_id: "prn_owner_demo",
          items: suggestionsStore,
          pending_count: suggestionsStore.filter((item) => item.status === "pending").length,
          next_cursor: null,
          total: suggestionsStore.length,
        };
        return jsonResponse(list, 200);
      }

      if (url.includes("/memories/suggestions/sug_demo_01/decide") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          decision: "accept" | "dismiss";
          override_scope?: MemoryItem["scope"];
        };
        const updatedSuggestion: MemorySuggestion = {
          ...suggestionsStore[0]!,
          status: body.decision === "accept" ? "accepted" : "dismissed",
          revision: 2,
          created_memory_id: body.decision === "accept" ? "mem_from_sug_01" : null,
        };
        suggestionsStore = [updatedSuggestion];
        const createdMemory =
          body.decision === "accept"
            ? makeMemoryItem({
                memory_id: "mem_from_sug_01",
                subject: updatedSuggestion.proposed_subject,
                content: updatedSuggestion.proposed_content,
                scope: body.override_scope ?? "user_private",
                room_id: body.override_scope === "room_shared" ? "room_night_wire" : null,
                bot_id: null,
                capture_method: "accepted_bot_suggestion",
                confirmation_status: "confirmed",
                version: 1,
                supersedes_memory_id: null,
              })
            : undefined;
        if (createdMemory) {
          memoriesStore = [createdMemory, ...memoriesStore];
        }
        const result: MemorySuggestionDecisionResult = {
          suggestion: updatedSuggestion,
          ...(createdMemory ? { created_memory: createdMemory } : {}),
          decided_at: "2026-12-26T06:15:00Z",
        };
        return jsonResponse(result, 200);
      }

      if (url.includes("/memories") && method === "GET" && !url.match(/\/memories\/mem_/)) {
        const list: MemoryList = {
          principal_id: "prn_owner_demo",
          items: memoriesStore,
          policy_version: policyStore.policy_version,
          next_cursor: null,
          total: memoriesStore.length,
        };
        return jsonResponse(list, 200);
      }

      if (url.endsWith("/memories") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          subject: string;
          content: string;
          scope: MemoryItem["scope"];
          room_id?: string | null;
          bot_id?: string | null;
          origin_evidence_ref?: string | null;
        };
        const created = makeMemoryItem({
          memory_id: "mem_saved_new_01",
          subject: body.subject,
          content: body.content,
          scope: body.scope,
          room_id: body.room_id ?? null,
          bot_id: body.bot_id ?? null,
          origin_evidence_ref: body.origin_evidence_ref ?? null,
          capture_method: "explicit_user_save",
          confirmation_status: "confirmed",
          version: 1,
          supersedes_memory_id: null,
        });
        memoriesStore = [created, ...memoriesStore];
        return jsonResponse(created, 201);
      }

      if (url.endsWith("/memories/mem_pref_0002") && method === "GET") {
        const found = memoriesStore.find((m) => m.memory_id === "mem_pref_0002")!;
        return jsonResponse(found, 200);
      }

      if (url.endsWith("/memories/mem_pref_0002") && method === "PATCH") {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          excluded_from_recall?: boolean;
        };
        memoriesStore = memoriesStore.map((item) =>
          item.memory_id === "mem_pref_0002"
            ? {
                ...item,
                revision: item.revision + 1,
                excluded_from_recall: body.excluded_from_recall ?? item.excluded_from_recall,
                status: body.excluded_from_recall ? "excluded" : "active",
              }
            : item,
        );
        return jsonResponse(
          memoriesStore.find((item) => item.memory_id === "mem_pref_0002")!,
          200,
        );
      }

      if (url.endsWith("/memories/mem_pref_0002/correct") && method === "POST") {
        if (triggerCorrectConflict) {
          triggerCorrectConflict = false;
          memoriesStore = memoriesStore.map((item) =>
            item.memory_id === "mem_pref_0002" ? { ...item, revision: item.revision + 1 } : item,
          );
          return makePrivacyConflictResponse("stale_revision");
        }
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          corrected_subject?: string;
          corrected_content: string;
        };
        const current = memoriesStore.find((item) => item.memory_id === "mem_pref_0002")!;
        const superseded: MemoryItem = {
          ...current,
          status: "superseded",
          revision: current.revision + 1,
          superseded_by_memory_id: "mem_pref_0003",
        };
        const nextVersion: MemoryItem = makeMemoryItem({
          memory_id: "mem_pref_0003",
          subject: body.corrected_subject ?? current.subject,
          content: body.corrected_content,
          version: 3,
          revision: 1,
          supersedes_memory_id: "mem_pref_0002",
          superseded_by_memory_id: null,
        });
        memoriesStore = [
          nextVersion,
          ...memoriesStore.map((item) => (item.memory_id === "mem_pref_0002" ? superseded : item)),
        ];
        const result: MemoryCorrectionResult = {
          superseded_memory: superseded,
          current_memory: nextVersion,
          corrected_at: "2026-12-26T06:20:00Z",
        };
        return jsonResponse(result, 201);
      }

      if (url.includes("/memories/mem_pref_0003") && method === "DELETE") {
        memoriesStore = memoriesStore.filter((item) => item.memory_id !== "mem_pref_0003");
        const newDeletion = makeDeletionRecord({
          deletion_id: "del_mem_0003",
          status: "completed",
          completed_at: "2026-12-26T06:25:05Z",
        });
        deletionsStore = [newDeletion, ...deletionsStore];
        const forgetResult: MemoryForgetResult = {
          memory_id: "mem_pref_0003",
          deletion_id: "del_mem_0003",
          status: "queued",
          immediately_unavailable: true,
          conversation_history_unaffected: true,
          backup_retention_days: 14,
          backup_retention_notice:
            "Encrypted backups follow a 14-day rolling window and reconcile this deletion journal.",
          surfaces: newDeletion.surfaces,
          requested_at: "2026-12-26T06:25:00Z",
        };
        return jsonResponse(forgetResult, 200);
      }

      if (url.endsWith("/me/exports") && method === "POST") {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          format: "json" | "json_with_markdown";
        };
        const exported: PrivacyExport = {
          export_id: "exp_demo_01",
          schema_version: "1.0",
          owner_principal_id: "prn_owner_demo",
          format: body.format,
          exported_at: "2026-12-26T06:22:00Z",
          memory_count: memoriesStore.length,
          items: memoriesStore,
          lineage: [
            {
              memory_id: "mem_pref_0002",
              version: 2,
              supersedes_memory_id: "mem_pref_0001",
              origin_evidence_ref: "evd_filing_001",
              recorded_at: "2026-12-20T14:15:00Z",
            },
          ],
          markdown_companion:
            body.format === "json_with_markdown"
              ? "# TerminalQ Memory Export\n\n- Single-name concentration cap preference (v2)"
              : null,
          excluded_forgotten_count: 1,
          vault_values_excluded: true,
        };
        return jsonResponse(exported, 200);
      }

      if (url.endsWith("/me/deletions") && method === "GET") {
        const list: DeletionStatusList = {
          principal_id: "prn_owner_demo",
          items: deletionsStore,
          outstanding_count: deletionsStore.filter((item) => item.status !== "completed").length,
          completed_count: deletionsStore.filter((item) => item.status === "completed").length,
          backup_retention_days: 14,
          backup_retention_notice:
            "Encrypted local backups age out over 14 days and reconcile this deletion journal.",
          next_cursor: null,
          total: deletionsStore.length,
        };
        return jsonResponse(list, 200);
      }

      if (url.endsWith("/rooms/room_night_wire/privacy-policy") && method === "GET") {
        return jsonResponse(policyStore, 200);
      }

      if (url.endsWith("/rooms/room_night_wire/privacy-policy") && method === "PUT") {
        const body = JSON.parse(String(init?.body ?? "{}")) as {
          memory_capture_mode: RoomPrivacyPolicy["memory_capture_mode"];
          memory_recall_enabled: boolean;
        };
        policyStore = {
          ...policyStore,
          policy_version: policyStore.policy_version + 1,
          memory_capture_mode: body.memory_capture_mode,
          memory_recall_enabled: body.memory_recall_enabled,
        };
        return jsonResponse(policyStore, 200);
      }

      return new Response("Not Found", { status: 404 });
    });

    interface HarnessViewProps {
      readonly state: ReturnType<typeof useMemoryControls>;
    }

    function HarnessView({ state }: HarnessViewProps) {
      return (
        <MemoryPanel
          memories={state.memories}
          selectedMemoryId={state.selectedMemoryId}
          suggestions={state.suggestions}
          roomPrivacyPolicy={state.roomPrivacyPolicy}
          activeRoomId="room_night_wire"
          availableBots={[{ id: "bot_risk_desk", label: "Risk Desk Bot" }]}
          availableRooms={[{ id: "room_night_wire", label: "Night Wire Desk" }]}
          loading={state.loading}
          creating={state.creating}
          exporting={state.exporting}
          updatingPolicy={state.updatingPolicy}
          busyMemoryIds={state.busyMemoryIds}
          busySuggestionIds={state.busySuggestionIds}
          errorMessage={state.error?.detail ?? null}
          conflictByMemoryId={state.conflictByMemoryId}
          conflictBySuggestionId={state.conflictBySuggestionId}
          policyConflict={state.policyConflict}
          lastExport={state.lastExport}
          announcement={state.announcement}
          onSelectMemory={state.selectMemory}
          onInspectMemory={state.inspectMemory}
          onSaveMemory={state.saveMemory}
          onUpdateMemory={state.updateMemory}
          onCorrectMemory={state.correctMemory}
          onForgetMemory={state.forgetMemory}
          onDecideSuggestion={state.decideSuggestion}
          onExportMemories={state.exportMemories}
          onClearExport={state.clearExport}
          onUpdateRoomPrivacyPolicy={state.updateRoomPrivacyPolicy}
          onRefreshMemory={state.refreshMemory}
          onRefreshSuggestion={state.refreshSuggestion}
          onRefreshPolicy={state.refreshPolicy}
          onRefreshAll={state.refresh}
        />
      );
    }

    function Harness() {
      const state = useMemoryControls({
        roomId: "room_night_wire",
        fetchImplementation: fetchMock,
      });
      return <HarnessView state={state} />;
    }

    render(<Harness />);

    await waitFor(() => {
      expect(screen.getByTestId("memory-detail-card")).toBeTruthy();
    });

    // 1. Active capture & recall policy clearly displayed
    const policyBanner = screen.getByTestId("memory-policy-banner");
    const capture = within(policyBanner).getByRole("combobox", { name: "Save memories in this room" });
    expect((capture as HTMLSelectElement).value).toBe("suggest_only");
    expect(within(capture).getByRole("option", { name: "Confirm bot suggestions" })).toBeTruthy();
    const recall = within(policyBanner).getByRole("checkbox", { name: /Allow authorized memory recall/ });
    expect((recall as HTMLInputElement).checked).toBe(true);

    // 2. The storage distinctions remain accessible without pushing down the list.
    const boundaries = screen.getByTestId("memory-context-boundaries");
    fireEvent.click(within(boundaries).getByText("What gets saved?"));
    expect(within(boundaries).getByText("Conversation history")).toBeTruthy();
    expect(within(boundaries).getByText("Saved memory")).toBeTruthy();
    expect(within(boundaries).getByText("Temporary working context")).toBeTruthy();
    expect(within(boundaries).getByText(/discards its working notes/)).toBeTruthy();

    // 3. Bot "Remember this?" suggestion distinguished as inferred -> accept with scope override
    const suggestionCard = screen.getByTestId("memory-suggestion-sug_demo_01");
    expect(within(suggestionCard).getByText(/Inferred · Awaiting your confirmation/i)).toBeTruthy();
    fireEvent.change(
      within(suggestionCard).getByLabelText(/Scope override for Quarterly liquidity floor/i),
      { target: { value: "user_private" } },
    );
    fireEvent.click(within(suggestionCard).getByRole("button", { name: /Accept & confirm/i }));
    await waitFor(() => {
      expect(screen.queryByTestId("memory-suggestion-sug_demo_01")).toBeNull();
      expect(screen.getByTestId("memory-detail-card").textContent).toContain(
        "Quarterly liquidity floor",
      );
    });

    // 4. Explicit save memory flow (focus moves to subject input, Escape restores focus)
    const saveToggle = screen.getByRole("button", { name: "Save memory" });
    fireEvent.click(saveToggle);
    const saveForm = screen.getByRole("form", { name: "Save explicit memory" });
    const subjectInput = within(saveForm).getByLabelText("Memory subject");
    expect(document.activeElement).toBe(subjectInput);

    fireEvent.keyDown(saveForm, { key: "Escape" });
    expect(document.activeElement).toBe(saveToggle);

    fireEvent.click(saveToggle);
    const reopenedSaveForm = screen.getByRole("form", { name: "Save explicit memory" });
    fireEvent.change(within(reopenedSaveForm).getByLabelText("Memory subject"), {
      target: { value: "Dividend reinvestment note" },
    });
    fireEvent.change(within(reopenedSaveForm).getByLabelText("Memory content"), {
      target: { value: "Keep synthetic cash sweep above 3% buffer." },
    });
    await act(async () => {
      fireEvent.submit(reopenedSaveForm);
    });
    await waitFor(() => {
      expect(screen.getByTestId("memory-detail-card").textContent).toContain(
        "Dividend reinvestment note",
      );
    });

    // 5. Select mem_pref_0002 to inspect supersession lineage (v1 -> v2)
    fireEvent.click(
      screen.getByRole("button", {
        name: /Single-name concentration cap preference.*v2/i,
      }),
    );
    const lineage = screen.getByTestId("memory-lineage-section");
    expect(lineage.textContent).toContain("v1 · mem_pref_0001");
    expect(lineage.textContent).toContain("v2 · mem_pref_0002");

    // 6. Exclude from recall (wait for inspectMemory to settle)
    const detail = screen.getByTestId("memory-detail-card");
    const excludeBtn = within(detail).getByRole("button", { name: "Exclude from recall" }) as HTMLButtonElement;
    await waitFor(() => {
      expect(excludeBtn.disabled).toBe(false);
    });
    fireEvent.click(excludeBtn);
    await waitFor(() => {
      expect(within(detail).getByRole("button", { name: "Re-include in recall" })).toBeTruthy();
    });

    // 7. Correct memory -> hits HTTP 409 stale_revision first -> focus moves to Refresh memory state
    fireEvent.click(within(detail).getByRole("button", { name: "Correct memory" }));
    const correctForm = screen.getByRole("form", { name: "Correct saved memory" });
    fireEvent.change(within(correctForm).getByLabelText("Corrected content"), {
      target: { value: "Maintain single-name synthetic exposure at or below 10%." },
    });
    await act(async () => {
      fireEvent.submit(correctForm);
    });

    await waitFor(() => {
      expect(within(detail).getByRole("alert").textContent).toMatch(/HTTP 409/i);
    });
    const refreshMemoryBtn = within(detail).getByRole("button", {
      name: "Refresh memory state",
    });
    expect(document.activeElement).toBe(refreshMemoryBtn);

    // Refresh memory state -> retry correction -> creates v3
    fireEvent.click(refreshMemoryBtn);
    await waitFor(() => {
      expect(within(detail).queryByRole("alert")).toBeNull();
    });

    fireEvent.click(within(detail).getByRole("button", { name: "Correct memory" }));
    const retryCorrectForm = screen.getByRole("form", { name: "Correct saved memory" });
    fireEvent.change(within(retryCorrectForm).getByLabelText("Corrected content"), {
      target: { value: "Maintain single-name synthetic exposure at or below 10%." },
    });
    await act(async () => {
      fireEvent.submit(retryCorrectForm);
    });
    await waitFor(() => {
      expect(screen.getByTestId("memory-detail-card").textContent).toContain("mem_pref_0003");
      expect(screen.getByTestId("memory-detail-card").textContent).toContain("Version v3");
    });

    // 8. Export JSON + Markdown
    fireEvent.click(screen.getByRole("button", { name: "Export JSON + Markdown" }));
    await waitFor(() => {
      const receipt = screen.getByTestId("memory-export-receipt");
      expect(receipt.textContent).toContain("exp_demo_01");
      expect(receipt.textContent).toContain("Vault values excluded: Yes");
      expect(receipt.textContent).toContain("# TerminalQ Memory Export");
    });

    // 9. Forget memory (two-step confirmation)
    const updatedDetail = screen.getByTestId("memory-detail-card");
    fireEvent.click(within(updatedDetail).getByRole("button", { name: "Forget memory" }));
    const confirmForgetBtn = within(updatedDetail).getByRole("button", {
      name: "Confirm forget",
    });
    expect(document.activeElement).toBe(confirmForgetBtn);
    fireEvent.click(confirmForgetBtn);

    await waitFor(() => {
      expect(screen.getByTestId("memory-detail-card").textContent).not.toContain("mem_pref_0003");
    });
  });
});

describe("MemoryCitationChip visibility & privacy guarantees", () => {
  it("lets authorized readers expand origin evidence, owner, scope, version, and date and collapses on Escape", () => {
    const citation: MemoryCitation = {
      citation_id: "cit_auth_01",
      memory_id: "mem_pref_0002",
      visibility: "owner_private",
      version: 2,
      scope: "user_private",
      owner_principal_id: "prn_owner_demo",
      subject: "Single-name concentration cap preference",
      excerpt: "Maintain single-name synthetic exposure at or below 12%.",
      origin_evidence_ref: "evd_filing_001",
      confirmation_status: "confirmed",
      display_label: "Single-name concentration cap",
      recorded_at: "2026-12-20T14:15:00Z",
      recalled_at: "2026-12-26T06:00:00Z",
    };

    render(<MemoryCitationChip citation={citation} />);
    const chipBtn = screen.getByRole("button", { name: /Single-name concentration cap/i });
    expect(chipBtn.getAttribute("aria-expanded")).toBe("false");

    chipBtn.focus();
    fireEvent.click(chipBtn);
    expect(chipBtn.getAttribute("aria-expanded")).toBe("true");
    const controlsId = chipBtn.getAttribute("aria-controls")!;
    const region = document.getElementById(controlsId)!;
    expect(region.textContent).toContain("evd_filing_001");
    expect(region.textContent).toContain("prn_owner_demo");
    expect(region.textContent).toContain("User private");
    expect(region.textContent).toContain("v2");
    expect(region.textContent).toContain("2026-12-20T14:15:00Z");

    fireEvent.keyDown(chipBtn, { key: "Escape" });
    expect(chipBtn.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(chipBtn);
  });

  it("renders opaque Restricted reference and Deleted reference labels with zero private titles or previews", () => {
    const restrictedCitation: MemoryCitation = {
      citation_id: "cit_restricted_01",
      memory_id: "mem_secret_01",
      visibility: "restricted",
      version: 1,
      scope: "user_private",
      owner_principal_id: "prn_other_owner",
      subject: "PRIVATE PORTFOLIO TITLE MUST NOT RENDER",
      excerpt: "PRIVATE PREVIEW MUST NOT RENDER",
      origin_evidence_ref: "evd_private_999",
      display_label: "PRIVATE DISPLAY LABEL MUST NOT RENDER",
      recalled_at: "2026-12-26T06:00:00Z",
    };

    const deletedCitation: MemoryCitation = {
      citation_id: "cit_deleted_01",
      memory_id: "mem_deleted_01",
      visibility: "deleted",
      version: 1,
      subject: "DELETED TITLE MUST NOT RENDER",
      excerpt: "DELETED EXCERPT MUST NOT RENDER",
      display_label: "DELETED LABEL MUST NOT RENDER",
      recalled_at: "2026-12-26T06:00:00Z",
    };

    const { container } = render(
      <div>
        <MemoryCitationChip citation={restrictedCitation} />
        <MemoryCitationChip citation={deletedCitation} />
      </div>,
    );

    expect(screen.getByText("Restricted reference")).toBeTruthy();
    expect(screen.getByText("Deleted reference")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    expect(container.textContent).not.toContain("PRIVATE PORTFOLIO TITLE");
    expect(container.textContent).not.toContain("PRIVATE PREVIEW");
    expect(container.textContent).not.toContain("PRIVATE DISPLAY LABEL");
    expect(container.textContent).not.toContain("evd_private_999");
    expect(container.textContent).not.toContain("prn_other_owner");
    expect(container.textContent).not.toContain("DELETED TITLE");
    expect(container.textContent).not.toContain("DELETED EXCERPT");
  });
});

describe("DeletionStatusPanel workflows and temporary-room promotion", () => {
  it("distinguishes saved-memory deletion from conversation history, shows per-surface purge, 14-day backup exception, 24h temp rules, and requires promotion confirmation", async () => {
    const onPromote = vi.fn(async () => ({}) as RoomDetail);
    const onRenew = vi.fn(async () => ({}) as RoomDetail);

    render(
      <DeletionStatusPanel
        deletions={[makeDeletionRecord()]}
        backupRetentionDays={14}
        roomPolicy={makeTemporaryRoomPolicy()}
        roomRevision={4}
        roomExpiresAt="2026-12-27T06:00:00Z"
        onPromoteTemporaryRoom={onPromote}
        onRenewTemporaryRoom={onRenew}
      />,
    );

    // Saved-memory vs conversation-history distinction
    const distinction = screen.getByTestId("deletion-history-distinction");
    expect(distinction.textContent).toMatch(/Conversation history is retained independently/i);

    // 14-day backup exception
    const backupNotice = screen.getByTestId("backup-exception-notice");
    expect(backupNotice.textContent).toMatch(/14-day backup exception/i);

    // Per-surface purge status in words
    const recordEl = screen.getByTestId("deletion-record-del_mem_0001");
    expect(within(recordEl).getByText("Primary store")).toBeTruthy();
    expect(within(recordEl).getByText("FTS5 search index")).toBeTruthy();
    expect(within(recordEl).getByText("Summaries")).toBeTruthy();
    expect(within(recordEl).getByText("Derived artifacts")).toBeTruthy();
    expect(within(recordEl).getByText("Replay payloads")).toBeTruthy();
    expect(within(recordEl).getAllByText("Purged").length).toBeGreaterThan(0);
    expect(within(recordEl).getAllByText("Pending purge").length).toBeGreaterThan(0);

    // Temporary room 24h expiry & survival rules
    const tempSection = screen.getByTestId("temporary-room-rules-section");
    expect(tempSection.textContent).toMatch(/24 hours \(24h\)/i);
    expect(tempSection.textContent).toMatch(/Excluded from encrypted backups: Yes/i);
    expect(tempSection.textContent).toMatch(/Content-free tombstone retained: Yes/i);

    // Renew 24h
    fireEvent.click(within(tempSection).getByRole("button", { name: "Extend 24h" }));
    expect(onRenew).toHaveBeenCalledWith({ extend_hours: 24, expected_revision: 4 });

    // Promotion confirmation requires explicit checkbox
    const promoteToggle = within(tempSection).getByRole("button", {
      name: "Promote to persistent room",
    });
    fireEvent.click(promoteToggle);
    const promoteForm = screen.getByRole("form", { name: "Confirm temporary room promotion" });
    const confirmCheckbox = within(promoteForm).getByLabelText(
      /I confirm promoting this temporary room/i,
    );
    expect(document.activeElement).toBe(confirmCheckbox);

    // Submitting without checkbox fails with alert
    await act(async () => {
      fireEvent.submit(promoteForm);
    });
    expect(within(promoteForm).getByRole("alert").textContent).toMatch(/Confirm that you want/i);
    expect(onPromote).not.toHaveBeenCalled();

    // Check confirmation and submit
    fireEvent.click(confirmCheckbox);
    fireEvent.change(within(promoteForm).getByLabelText("Promoted retention policy"), {
      target: { value: "days_90" },
    });
    await act(async () => {
      fireEvent.submit(promoteForm);
    });

    expect(onPromote).toHaveBeenCalledWith({
      confirm_promotion: true,
      enable_durable_memory: true,
      expected_revision: 4,
      retained_memory_scope: "room_shared",
      audience_scope: "room_members",
      retention_policy: "days_90",
    });
    expect(document.activeElement).toBe(promoteToggle);
  });
});

describe("App mounted privacy drawer, visual parity, and WCAG 2.2 AA", () => {
  it("keeps privacy drawer closed on initial render with zero extra fetches and mounts all privacy panels when opened", async () => {
    const fetchSpy = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/rooms")) {
        return jsonResponse({ rooms: [roomSnapshot.room] });
      }
      if (url.includes("/snapshot")) {
        return jsonResponse(roomSnapshot);
      }
      if (url.includes("/me/services")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          next_cursor: null,
          total: 0,
        });
      }
      if (url.includes("/me/disclosures")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          next_cursor: null,
          total: 0,
        });
      }
      if (url.includes("/memories/suggestions")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [],
          pending_count: 0,
          next_cursor: null,
          total: 0,
        });
      }
      if (url.includes("/memories")) {
        return jsonResponse(goldenMemories);
      }
      if (url.includes("/me/deletions")) {
        return jsonResponse({
          principal_id: "prn_owner_demo",
          items: [makeDeletionRecord()],
          outstanding_count: 1,
          completed_count: 0,
          backup_retention_days: 14,
          backup_retention_notice:
            "Encrypted local backups follow a 14-day rolling retention window.",
          next_cursor: null,
          total: 1,
        });
      }
      if (url.includes("/privacy-policy")) {
        return jsonResponse(makeTemporaryRoomPolicy());
      }
      return jsonResponse({}, 404);
    });
    vi.stubGlobal("fetch", fetchSpy);

    render(<App productName="TerminalQ" privacyRoomId="room_temp_01" />);

    // Closed by default on initial render -> visual parity preserved, zero privacy endpoints called
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    const calledUrlsBeforeOpen = fetchSpy.mock.calls.map(([arg]) => String(arg));
    expect(calledUrlsBeforeOpen.some((u) => u.includes("/memories"))).toBe(false);
    expect(calledUrlsBeforeOpen.some((u) => u.includes("/me/services"))).toBe(false);
    expect(calledUrlsBeforeOpen.some((u) => u.includes("/me/deletions"))).toBe(false);

    // Open drawer via visible masthead PRIVACY button (zero off-screen hiding)
    const toggleBtn = screen.getByTestId("masthead-privacy-button");
    expect(toggleBtn.closest("header")).not.toBeNull();
    expect(toggleBtn.textContent).toContain("Privacy");
    fireEvent.click(toggleBtn);

    const drawer = await screen.findByTestId("privacy-drawer");
    expect(drawer.getAttribute("role")).toBe("dialog");
    expect(screen.getByTestId("privacy-scope-banner").textContent).toContain("room_temp_01");

    // Keyboard tab navigation across SERVICES -> MEMORY -> ROOM PRIVACY -> EXPORTS & PURGE
    const servicesTab = screen.getByRole("tab", { name: /^SERVICES/i });
    await waitFor(() => {
      expect(screen.getByTestId("services-panel")).toBeTruthy();
    });
    servicesTab.focus();
    fireEvent.keyDown(servicesTab, { key: "ArrowRight" });
    await waitFor(() => {
      expect(screen.getByTestId("memory-panel")).toBeTruthy();
      expect(screen.getByTestId("active-memory-citations")).toBeTruthy();
    });

    const memoryTab = screen.getByRole("tab", { name: /^MEMORY/i });
    fireEvent.keyDown(memoryTab, { key: "ArrowRight" });
    await waitFor(() => {
      expect(screen.getByTestId("room-privacy-section")).toBeTruthy();
      expect(screen.getByTestId("disclosures-section")).toBeTruthy();
    });

    const roomPrivacyTab = screen.getByRole("tab", { name: /^ROOM PRIVACY/i });
    fireEvent.keyDown(roomPrivacyTab, { key: "ArrowRight" });
    await waitFor(() => {
      expect(screen.getByTestId("privacy-exports-section")).toBeTruthy();
      expect(screen.getByTestId("deletion-status-panel")).toBeTruthy();
    });

    // Escape closes drawer and restores focus to masthead PRIVACY button
    fireEvent.keyDown(drawer, { key: "Escape" });
    expect(screen.queryByTestId("privacy-drawer")).toBeNull();
    expect(document.activeElement).toBe(toggleBtn);
  });

  it("verifies WCAG 2.2 AA contrast ratios, reduced-motion safety, and 320px narrow-viewport reflow", () => {
    const tokensCss = readFileSync(TOKENS_CSS_PATH, "utf8");
    const tokenMap = new Map<string, string>();
    for (const match of tokensCss.matchAll(/(--nw-[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
      tokenMap.set(match[1]!, match[2]!.trim());
    }

    const parseHex = (hex: string) => {
      const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
      if (!m) {
        throw new Error(`Expected 6-digit hex color, got ${hex}`);
      }
      return {
        r: Number.parseInt(m[1]!.slice(0, 2), 16),
        g: Number.parseInt(m[1]!.slice(2, 4), 16),
        b: Number.parseInt(m[1]!.slice(4, 6), 16),
      };
    };

    const luminance = (c: { r: number; g: number; b: number }) => {
      const lin = (ch: number) => {
        const s = ch / 255;
        return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
    };

    const ratio = (fgToken: string, bgToken: string) => {
      const l1 = luminance(parseHex(tokenMap.get(fgToken)!));
      const l2 = luminance(parseHex(tokenMap.get(bgToken)!));
      return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    };

    const pairs: ReadonlyArray<readonly [string, string]> = [
      ["--nw-ink", "--nw-panel-bg"],
      ["--nw-ink", "--nw-card-bg"],
      ["--nw-ink", "--nw-rail-bg"],
      ["--nw-copy", "--nw-rail-bg"],
      ["--nw-dim", "--nw-panel-bg"],
      ["--nw-dim", "--nw-card-bg"],
      ["--nw-accent", "--nw-panel-bg"],
      ["--nw-accent", "--nw-card-bg"],
      ["--nw-action-ink", "--nw-accent"],
      ["--nw-positive-green", "--nw-rail-bg"],
      ["--nw-action-ink", "--nw-positive-green"],
      ["--nw-dissent-red", "--nw-rail-bg"],
      ["--nw-system-blue", "--nw-rail-bg"],
    ];

    for (const [fg, bg] of pairs) {
      expect(ratio(fg, bg), `${fg} on ${bg}`).toBeGreaterThanOrEqual(4.5);
    }

    const { container } = render(
      <div style={{ width: "320px", maxWidth: "320px" }}>
        <MemoryPanel
          memories={[makeMemoryItem()]}
          suggestions={[makeMemorySuggestion()]}
          roomPrivacyPolicy={makeTemporaryRoomPolicy()}
        />
        <MemoryCitationChip
          citation={{
            citation_id: "cit_reflow_01",
            memory_id: "mem_pref_0002",
            visibility: "owner_private",
            version: 2,
            scope: "user_private",
            owner_principal_id: "prn_owner_demo",
            subject: "Single-name concentration cap",
            display_label: "Single-name concentration cap",
            recalled_at: "2026-12-26T06:00:00Z",
          }}
        />
        <DeletionStatusPanel
          deletions={[makeDeletionRecord()]}
          roomPolicy={makeTemporaryRoomPolicy()}
        />
      </div>,
    );

    const memorySection = screen.getByTestId("memory-panel");
    const deletionSection = screen.getByTestId("deletion-status-panel");
    expect(memorySection.classList.contains("tq-privacy-section")).toBe(true);
    expect(deletionSection.classList.contains("tq-privacy-section")).toBe(true);
    const privacyCss = readFileSync(resolve(WEB_ROOT, "src/nightwire/privacy.css"), "utf8");
    const sectionRule = privacyCss.match(/\.tq-privacy-section,[^{]+\{([^}]+)\}/)?.[1];
    expect(sectionRule).toContain("max-width: 100%");
    expect(sectionRule).toContain("min-width: 0");
    expect(sectionRule).toContain("overflow-wrap: anywhere");

    // Zero inline animations or transitions (WCAG 2.3.3 reduced motion)
    for (const element of container.querySelectorAll<HTMLElement>("*")) {
      expect(element.style.animation).toBe("");
      expect(element.style.transition).toBe("");
    }
  });
});
