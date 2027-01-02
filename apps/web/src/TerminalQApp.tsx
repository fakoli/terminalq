import "./styles/tokens.css";
import "./styles/global.css";

import { AccountContext } from "./accounts/context";
import { useCallback, useContext, useEffect, useState } from "react";

import type { MastheadPrivacyTriggerProps } from "./AppPrivacyController";
import {
  AddBotDialog,
  type AddBotLibraryEntry,
  type CreateCustomBotPayload,
} from "./components/AddBotDialog";
import type { BotCharacterId } from "./components/BotAvatar";
import {
  BotCharacterSheetModal,
  type CreateCharacterBotPayload,
} from "./components/BotCharacterSheetModal";
import type {
  BadgeBotSummary,
  BadgeCancelConflictNotice,
  BadgeRuntimeBotRun,
} from "./components/BotCapabilityBadge";
import type { ThreadContribution } from "./components/MessageThreadList";
import { NightWireShell } from "./components/NightWireShell";
import type {
  ComposerMessageCreated,
  ComposerPolicy,
  ComposerScenarioStarter,
} from "./components/RoomComposer";
import {
  RoomCreateDialog,
  type RoomCreatePayload,
  type RoomPromotePayload,
  type RoomPromotionTarget,
} from "./components/RoomCreateDialog";
import {
  RoomInviteDialog,
  type InviteCreatePayload,
} from "./components/RoomInviteDialog";
import type {
  InspectorBookData,
  InspectorBriefingData,
  InspectorEvidenceItem,
  InspectorLedgerData,
  InspectorToolReceipt,
  InspectorVerdictData,
} from "./components/RoomInspector";
import type {
  RailPresenceSnapshot,
  RailRoomMember,
  RailRoomSummary,
  RailUnreadCounts,
} from "./components/RoomsRail";
import {
  RoomsWorkspaceLayout,
  type WorkspaceReadingPosition,
  type WorkspaceRoomPin,
  type WorkspaceStreamStatus,
} from "./components/RoomsWorkspaceLayout";
import type {
  CardApprovalDecisionInput,
  CardApprovalRequestSummary,
} from "./components/ToolApprovalCard";
import type { TurnActivityData } from "./components/TurnActivityBar";
import { useRoomConversationFeed } from "./hooks/useAddressingPreview";
import { useBotAvatars } from "./hooks/useBotAvatars";
import { useBotExtensions } from "./hooks/useBotExtensions";
import type {
  BotLoadoutFullResponse,
  BotLoadoutRecord,
  CatalogMcpRecord,
  CatalogPluginRecord,
  CatalogSkillRecord,
  ExtensionsCatalogSnapshot,
  HeartbeatPulseResponse,
  McpDiscoverResponse,
  PutBotLoadoutPayload,
  UpsertMcpInput,
  UpsertPluginInput,
  UpsertSkillInput,
} from "./api/botExtensionsTypes";
import {
  useLastRoom,
  type LastRoomAuthorizationLossReason,
  type LastRoomState,
} from "./hooks/useLastRoom";
import {
  useRoomsWorkspace,
  type RoomsAuthorizationLossReason,
} from "./hooks/useRoomsWorkspace";
import {
  useRuntimeControls,
  type RuntimeAuthorizationLossReason,
} from "./hooks/useRuntimeControls";
import { useShellAssets, type ShellAssetState } from "./hooks/useShellAssets";
import type { BookArtifactView } from "./nightwire/BookPanel";
import type { DeskRailRoomSummary } from "./nightwire/DeskRail";
import type { LedgerArtifactView } from "./nightwire/LedgerPanel";
import type { WireBriefingArtifact, WireVerdictArtifact } from "./nightwire/mentions";
import {
  NightWireWorkspace,
  type NightWireActiveRoomContext,
  type NightWirePanelErrors,
  type NightWireRetryingPanels,
  type NightWireWorkspaceSession,
  type NightWireWorkspaceSnapshot,
} from "./nightwire/NightWireWorkspace";
import {
  useNightWireDesk,
  type NightWireAuthorizationLossReason,
} from "./nightwire/useNightWireDesk";

export type AppAuthorizationLossReason =
  | LastRoomAuthorizationLossReason
  | RoomsAuthorizationLossReason
  | RuntimeAuthorizationLossReason
  | NightWireAuthorizationLossReason;

export type ActiveRoomContext = NightWireActiveRoomContext;

export interface NightWireAppOptions {
  readonly baseUrl?: string;
  readonly initialSession?: NightWireWorkspaceSession | null;
  readonly loadSession?: boolean;
  readonly pollingIntervalMs?: number;
  readonly reconnectDelaysMs?: readonly number[];
  readonly panelErrors?: NightWirePanelErrors;
  readonly retryingPanels?: NightWireRetryingPanels;
  readonly onRetryPanel?: (panel: "mandate" | "book" | "ledger") => void | Promise<void>;
}

export interface TerminalQAppViewProps {
  readonly productName: string;
  readonly state: LastRoomState;
  readonly assetState?: ShellAssetState;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly enableMultiRoom?: boolean;
  readonly principalId?: string | null;
  readonly resolvedPrincipalId?: string | null;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

interface WorkspaceRoomEntryView {
  readonly room_id: string;
  readonly title: string;
  readonly profile: "night_wire" | "general";
  readonly revision: number | bigint;
  readonly role: "owner" | "member" | "bot";
  readonly room_role?: "owner" | "member" | "viewer";
  readonly room_kind?: "persistent" | "temporary";
  readonly room_status?: "active" | "archived" | "expired";
  readonly expires_at?: string | null;
  readonly unread_counts?: RailUnreadCounts;
}

interface WorkspaceActiveDetailView {
  readonly room: {
    readonly room_id: string;
    readonly title: string;
    readonly profile: "night_wire" | "general";
    readonly owner_principal_id: string;
    readonly revision: number;
  };
  readonly policy: ComposerPolicy & {
    readonly expires_at?: string | null;
  };
}

interface FallbackRoomDescriptor {
  readonly room_id: string;
  readonly title: string;
  readonly profile: "night_wire" | "general";
  readonly revision: number;
  readonly owner_principal_id: string;
}

interface SharedRoomsBridgeProps {
  readonly rooms: readonly WorkspaceRoomEntryView[];
  readonly activeRoomId: string | null;
  readonly activeRoomDetail: WorkspaceActiveDetailView | null;
  readonly activeMembers: readonly RailRoomMember[];
  readonly activeDraftBody: string;
  readonly activeReadingPosition: WorkspaceReadingPosition;
  readonly activePresence: RailPresenceSnapshot | null;
  readonly unreadByRoomId: Readonly<Record<string, RailUnreadCounts>>;
  readonly hasUnsentDraftByRoomId: Readonly<Record<string, boolean>>;
  readonly onSelectRoom: (roomId: string) => void;
  readonly onUpdateDraftBody: (roomId: string, patch: { readonly body?: string }) => void;
  readonly onClearDraft: (roomId: string) => Promise<void>;
  readonly onSaveReadingPosition: (
    roomId: string,
    position: { readonly contributionId?: string | null; readonly scrollTop?: number },
  ) => void;
  readonly onAdvanceReadState: (
    roomId: string,
    lastReadSeq: number,
    options?: { readonly contributionId?: string | null; readonly markAllRead?: boolean },
  ) => Promise<unknown>;
  readonly onCreateRoom: (request: RoomCreatePayload) => Promise<{ readonly room: { readonly room_id: string } }>;
  readonly onUpdateRoomReplyPolicy?: (
    roomId: string,
    replyPolicy: {
      readonly mode: "explicit_only" | "coordinator_opt_in";
      readonly coordinator_principal_id: string | null;
      readonly allow_broadcast: boolean;
      readonly allow_handoffs: boolean;
    },
    expectedRevision: number,
    expectedPolicyRevision?: number,
  ) => Promise<unknown>;
  readonly onPromoteRoom: (roomId: string, request: RoomPromotePayload) => Promise<unknown>;
  readonly onCreateInvitation: (roomId: string, request: InviteCreatePayload) => Promise<unknown>;
  readonly onSetBotPaused: (roomId: string, principalId: string, paused: boolean, revision: number) => Promise<void>;
  readonly onAttachBotToRoom: (
    roomId: string,
    botPrincipalId: string,
    expectedRosterRevision?: number,
  ) => Promise<void>;
}

interface SharedRuntimeBridgeProps {
  readonly runtimeStreamStatus: WorkspaceStreamStatus;
  readonly workspaceMode?: "synthetic" | "live";
  readonly bots: readonly BadgeBotSummary[];
  readonly activeRuns: readonly BadgeRuntimeBotRun[];
  readonly receipts: readonly InspectorToolReceipt[];
  readonly approvals: readonly CardApprovalRequestSummary[];
  readonly pendingApprovalCount: number;
  readonly busyRunIds: ReadonlySet<string>;
  readonly cancelConflictByRunId: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onDecideApproval: (
    approvalId: string,
    request: CardApprovalDecisionInput,
  ) => Promise<unknown>;
  readonly onRefreshApprovals: () => Promise<void>;
  readonly onCancelRun: (
    runId: string,
    request?: { readonly expected_revision?: number },
  ) => Promise<unknown>;
  readonly onCreateBot: (input: {
    readonly display_name: string;
    readonly role: string;
    readonly instructions: string;
    readonly model_id: string;
  }) => Promise<BadgeBotSummary>;
  readonly onRefreshRuntimeState: () => Promise<void>;
  readonly botAvatarByPrincipalId: Readonly<Record<string, BotCharacterId>>;
  readonly onSelectBotAvatar: (principalId: string, characterId: BotCharacterId) => void;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isSafeNonNegativeInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === "string" && value.length > 0;
}

/**
 * Narrow validated `night_wire` room snapshots that carry enriched Night Wire
 * desk profile fields (starters, specialist callsigns/marks, interactive
 * mandate options, book cap status, conflict-first provenance ledger, or
 * 3-column verdict strip) so `TerminalQApp` mounts `NightWireWorkspace`
 * without unchecked casts while keeping minimal foundation snapshots and
 * general-profile rooms on `NightWireShell` / `RoomsWorkspaceLayout`.
 */
function isNightWireWorkspaceSnapshot(
  snapshot: LastRoomState["snapshot"],
  expectedRoomId: string | null,
): snapshot is NonNullable<LastRoomState["snapshot"]> & NightWireWorkspaceSnapshot {
  if (
    !snapshot ||
    !isNonEmptyString(expectedRoomId) ||
    !isRecord(snapshot.room) ||
    snapshot.room.profile !== "night_wire"
  ) {
    return false;
  }

  if (
    snapshot.room.room_id !== expectedRoomId ||
    !isNonEmptyString(snapshot.room.title) ||
    !isNonEmptyString(snapshot.room.owner_principal_id) ||
    !isSafeNonNegativeInteger(snapshot.room.revision) ||
    !isNonEmptyString(snapshot.room.created_at)
  ) {
    return false;
  }

  if (
    (snapshot.mode !== "synthetic" && snapshot.mode !== "live") ||
    typeof snapshot.synthetic !== "boolean" ||
    snapshot.synthetic !== (snapshot.mode === "synthetic") ||
    !isSafeNonNegativeInteger(snapshot.revision) ||
    !isRecord(snapshot.watermark) ||
    !isSafeNonNegativeInteger(snapshot.watermark.event_seq) ||
    !isNonEmptyString(snapshot.watermark.captured_at) ||
    !Array.isArray(snapshot.participants) ||
    !Array.isArray(snapshot.contributions) ||
    !Array.isArray(snapshot.artifacts) ||
    !Array.isArray(snapshot.evidence) ||
    !isRecord(snapshot.counts) ||
    !isSafeNonNegativeInteger(snapshot.counts.participants) ||
    !isSafeNonNegativeInteger(snapshot.counts.human_participants) ||
    !isSafeNonNegativeInteger(snapshot.counts.bot_participants) ||
    !isSafeNonNegativeInteger(snapshot.counts.contributions) ||
    !isSafeNonNegativeInteger(snapshot.counts.messages) ||
    !isSafeNonNegativeInteger(snapshot.counts.dispatches) ||
    !isSafeNonNegativeInteger(snapshot.counts.syntheses) ||
    !isSafeNonNegativeInteger(snapshot.counts.evidence_items) ||
    !isSafeNonNegativeInteger(snapshot.counts.dissent_items) ||
    !isNonEmptyString(snapshot.generated_at)
  ) {
    return false;
  }

  if (Array.isArray(snapshot.starters)) {
    return true;
  }

  if (
    snapshot.participants.some(
      (participant) =>
        isRecord(participant) &&
        (typeof participant.callsign === "string" ||
          typeof participant.mark === "string" ||
          typeof participant.activity_status === "string"),
    )
  ) {
    return true;
  }

  return snapshot.artifacts.some((artifact) => {
    if (!isRecord(artifact)) {
      return false;
    }
    switch (artifact.kind) {
      case "mandate":
        return (
          isRecord(artifact.options) ||
          typeof artifact.horizon === "string" ||
          typeof artifact.coverage === "string" ||
          typeof artifact.summary === "string"
        );
      case "book":
        return (
          isRecord(artifact.cap_status) || typeof artifact.target_mix_display === "string"
        );
      case "ledger":
        return (
          Array.isArray(artifact.provenance_entries) ||
          isSafeNonNegativeInteger(artifact.source_count)
        );
      case "verdict":
        return (
          typeof artifact.stance_label === "string" ||
          typeof artifact.move_summary === "string" ||
          typeof artifact.window_label === "string"
        );
      default:
        return false;
    }
  });
}

function mapSnapshotMembers(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
  activeMembers: readonly RailRoomMember[],
): readonly RailRoomMember[] {
  if (activeMembers.length > 0) {
    return activeMembers;
  }
  if (!deskSnapshot) {
    return [];
  }
  return deskSnapshot.participants.map((participant) => ({
    principal_id: participant.principal_id,
    kind: participant.kind,
    display_name: participant.display_name,
    ...(participant.handle ? { handle: participant.handle } : {}),
    room_role: participant.role === "owner" ? "owner" : "member",
    status: participant.status,
    ...(participant.specialty !== undefined ? { specialty: participant.specialty } : {}),
  }));
}

function mapFeedContributions(
  items: readonly ThreadContribution[],
): readonly ThreadContribution[] {
  return items;
}

function mapSnapshotContributions(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
): readonly ThreadContribution[] {
  if (!deskSnapshot) {
    return [];
  }
  return deskSnapshot.contributions.map((contribution) => {
    const raw = contribution as unknown as Record<string, unknown>;
    return {
      contribution_id: contribution.contribution_id,
      room_id: contribution.room_id,
      order: contribution.order,
      author: contribution.author,
      kind: contribution.kind,
      title: contribution.title,
      summary: contribution.summary,
      body: contribution.body,
      status: contribution.status,
      stance: contribution.stance ?? null,
      revision: contribution.revision,
      created_at: contribution.created_at,
      evidence_ids: contribution.evidence_ids,
      ...(contribution.linked_contribution_ids
        ? { linked_contribution_ids: contribution.linked_contribution_ids }
        : {}),
      ...(contribution.latency_ms !== undefined ? { latency_ms: contribution.latency_ms } : {}),
      ...(contribution.latency_display !== undefined
        ? { latency_display: contribution.latency_display }
        : {}),
      ...(contribution.dissent !== undefined ? { dissent: contribution.dissent } : {}),
      ...(typeof raw.in_collapsed_thread === "boolean"
        ? { in_collapsed_thread: raw.in_collapsed_thread }
        : {}),
      ...(typeof raw.linked_briefing_artifact_id === "string" ||
      raw.linked_briefing_artifact_id === null
        ? {
            linked_briefing_artifact_id: raw.linked_briefing_artifact_id as string | null,
          }
        : {}),
      ...(typeof raw.turn_id === "string" || raw.turn_id === null
        ? { turn_id: raw.turn_id as string | null }
        : {}),
      ...(typeof raw.parent_contribution_id === "string" ||
      raw.parent_contribution_id === null
        ? { parent_contribution_id: raw.parent_contribution_id as string | null }
        : {}),
    };
  });
}

function mapSnapshotTurns(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
): readonly TurnActivityData[] {
  const rawSummaries = (
    deskSnapshot as unknown as {
      readonly thread_summaries?: TurnActivityData["thread_summary"][];
    } | null
  )?.thread_summaries;
  if (!deskSnapshot || !rawSummaries || rawSummaries.length === 0) {
    return [];
  }
  return rawSummaries
    .filter((summary): summary is NonNullable<TurnActivityData["thread_summary"]> =>
      Boolean(summary),
    )
    .map((summary) => ({
      turn_id: summary.turn_id,
      room_id: deskSnapshot.room.room_id,
      revision: deskSnapshot.revision,
      initiator_principal_id: deskSnapshot.room.owner_principal_id,
      trigger_contribution_id: summary.trigger_contribution_id,
      root_contribution_id: summary.trigger_contribution_id,
      status: summary.status,
      input_cutoff_seq: deskSnapshot.watermark.event_seq,
      policy_revision: 1,
      roster_revision: 1,
      planned_bot_principal_ids: summary.participant_marks.map((mark) => mark.principal_id),
      runs: [],
      handoffs: [],
      missing_contributions: [],
      budget_usage: {
        bot_replies_used: summary.reply_count,
        max_bot_replies: Math.max(summary.reply_count, 5),
        max_hop_depth_used: summary.handoff_count > 0 ? 1 : 0,
        max_handoff_hops: 1,
        runs_used: summary.reply_count,
        max_runs: Math.max(summary.reply_count, 5),
        tool_calls_used: 0,
        max_tool_calls: 10,
        tokens_used: 0,
        token_budget: 32000,
        elapsed_ms: summary.wall_time_ms ?? 0,
        run_timeout_seconds: 60,
      },
      coordinator_synthesis_contribution_id: summary.synthesis_contribution_id ?? null,
      created_at: deskSnapshot.generated_at,
      updated_at: deskSnapshot.generated_at,
      settled_at: summary.status === "complete" ? deskSnapshot.generated_at : null,
      wall_time_ms: summary.wall_time_ms ?? null,
      convened_display: summary.convened_display ?? null,
      thread_summary: summary,
    }));
}

function mapSnapshotBriefing(
  briefing: WireBriefingArtifact | null,
): InspectorBriefingData | null {
  if (!briefing) {
    return null;
  }
  return {
    artifact_id: briefing.artifact_id,
    title: briefing.title,
    lede: briefing.lede,
    version: briefing.version,
    status: briefing.status,
    created_at: briefing.created_at,
    supersedes: briefing.supersedes ?? null,
    contribution_ids: briefing.contribution_ids,
    evidence_ids: briefing.evidence_ids,
  };
}

function mapSnapshotVerdict(
  verdict: WireVerdictArtifact | null,
): InspectorVerdictData | null {
  if (!verdict) {
    return null;
  }
  return {
    artifact_id: verdict.artifact_id,
    verdict: verdict.verdict,
    verdict_code: verdict.verdict_code,
    confidence_label: verdict.confidence_label,
    ...(verdict.stance_label ? { stance_label: verdict.stance_label } : {}),
    ...(verdict.move_summary ? { move_summary: verdict.move_summary } : {}),
    ...(verdict.window_label ? { window_label: verdict.window_label } : {}),
    ...(verdict.foot_note ? { foot_note: verdict.foot_note } : {}),
    dissent: verdict.dissent,
  };
}

function mapSnapshotLedger(ledger: LedgerArtifactView | null): InspectorLedgerData | null {
  if (!ledger) {
    return null;
  }
  const provenanceEntries = ledger.provenance_entries;
  if (provenanceEntries && provenanceEntries.length > 0) {
    return {
      artifact_id: ledger.artifact_id,
      ...(ledger.source_count !== undefined ? { source_count: ledger.source_count } : {}),
      ...(ledger.conflict_count !== undefined ? { conflict_count: ledger.conflict_count } : {}),
      entries: provenanceEntries.map((entry) => ({
        entry_id: entry.entry_id,
        tag: entry.tag,
        text: entry.text,
        status: entry.status,
        ...(entry.recorded_at ? { recorded_at: entry.recorded_at } : {}),
        ...(entry.evidence_ids ? { evidence_ids: entry.evidence_ids } : {}),
      })),
      ...(ledger.note ? { note: ledger.note } : {}),
    };
  }
  return {
    artifact_id: ledger.artifact_id,
    entries: ledger.entries.map((entry) => ({
      entry_id: entry.entry_id,
      tag: entry.label,
      text: entry.detail,
      status: "ok",
      recorded_at: entry.recorded_at,
      amount_display: entry.amount_display,
    })),
  };
}

function mapSnapshotBook(book: BookArtifactView | null): InspectorBookData | null {
  if (!book) {
    return null;
  }
  return {
    artifact_id: book.artifact_id,
    as_of: book.as_of,
    positions: book.positions,
    totals: book.totals,
    warnings: book.warnings,
    ...(book.cap_status ? { cap_status: book.cap_status } : {}),
    ...(book.target_mix_display ? { target_mix_display: book.target_mix_display } : {}),
  };
}

function mapEvidenceVisibility(
  visibility: string | undefined,
): InspectorEvidenceItem["visibility"] {
  switch (visibility) {
    case "owner_private":
    case "private":
      return "private";
    case "room_shared":
    case "shared":
      return "shared";
    case "restricted":
      return "restricted";
    case "deleted":
      return "deleted";
    default:
      return undefined;
  }
}

function mapSnapshotEvidence(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
): readonly InspectorEvidenceItem[] {
  if (!deskSnapshot) {
    return [];
  }
  return deskSnapshot.evidence.map((item) => {
    const raw = item as unknown as Record<string, unknown>;
    const mappedVisibility = mapEvidenceVisibility(
      typeof raw.visibility === "string" ? raw.visibility : undefined,
    );
    return {
      evidence_id: item.evidence_id,
      room_id: item.room_id,
      source_name: item.source_name,
      source_kind: item.source_kind,
      title: item.title,
      locator: item.locator,
      excerpt: item.excerpt,
      observation_time: item.observation_time,
      retrieved_at: item.retrieved_at,
      ...(mappedVisibility ? { visibility: mappedVisibility } : {}),
      ...(typeof raw.redacted_reason === "string" || raw.redacted_reason === null
        ? { redaction_reason: raw.redacted_reason as string | null }
        : {}),
      ...(typeof raw.conflict_group_id === "string" || raw.conflict_group_id === null
        ? { conflict_group_id: raw.conflict_group_id as string | null }
        : {}),
      ...(typeof raw.license_class === "string"
        ? {
            license_class: raw.license_class as InspectorEvidenceItem["license_class"],
          }
        : {}),
      ...(typeof raw.redistribution_allowed === "boolean"
        ? { redistribution_allowed: raw.redistribution_allowed }
        : {}),
      ...(typeof raw.attribution_text === "string" || raw.attribution_text === null
        ? { attribution_text: raw.attribution_text as string | null }
        : {}),
    };
  });
}

function mapSnapshotPins(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
): readonly WorkspaceRoomPin[] {
  const rawPins = (
    deskSnapshot as unknown as { readonly pins?: WorkspaceRoomPin[] } | null
  )?.pins;
  if (!deskSnapshot || !rawPins) {
    return [];
  }
  return rawPins.map((pin) => ({
    pin_id: pin.pin_id,
    room_id: pin.room_id,
    scope: pin.scope,
    target_kind: pin.target_kind,
    target_id: pin.target_id,
    target_seq: pin.target_seq,
    revision: pin.revision,
    label: pin.label ?? null,
    created_by_principal_id: pin.created_by_principal_id,
    created_at: pin.created_at,
    summary_pill: pin.summary_pill ?? null,
  }));
}

function mapSnapshotStarters(
  deskSnapshot: NightWireWorkspaceSnapshot | null,
): readonly ComposerScenarioStarter[] {
  if (!deskSnapshot || !deskSnapshot.starters) {
    return [];
  }
  return deskSnapshot.starters.map((starter) => ({
    starter_id: starter.starter_id,
    label: starter.label,
    prompt: starter.prompt,
    ...(starter.action_mode ? { action_mode: starter.action_mode } : {}),
  }));
}

function createFallbackRoomDescriptor(
  roomId: string,
  room: NonNullable<LastRoomState["snapshot"]>["room"],
): FallbackRoomDescriptor {
  return {
    room_id: roomId,
    title: room.title,
    profile: room.profile === "general" ? "general" : "night_wire",
    revision: room.revision,
    owner_principal_id: room.owner_principal_id,
  };
}

function mapBotSummaryToLibraryEntry(bot: BadgeBotSummary): AddBotLibraryEntry {
  return {
    bot_id: bot.bot_id,
    principal_id: bot.principal_id,
    status: bot.status,
    display_name: bot.definition.display_name,
    role: bot.definition.role,
    instructions_summary: bot.definition.instructions_summary,
    model_id: bot.definition.model_selection.model_id,
    provider_alias: bot.definition.model_selection.provider_alias,
    declared_capabilities: bot.definition.declared_capabilities,
  };
}

function toCreateLocalBotInput(payload: CreateCustomBotPayload) {
  return {
    display_name: payload.display_name,
    role: payload.role,
    instructions: payload.instructions,
    model_id: payload.model_id,
  };
}

function createSummaryFallbackRoomDescriptor(
  roomId: string,
  title: string,
  profile: "night_wire" | "general",
  revision: number,
): FallbackRoomDescriptor {
  return {
    room_id: roomId,
    title,
    profile,
    revision,
    owner_principal_id: "",
  };
}

function createPromotionTarget(
  roomId: string,
  matched: WorkspaceRoomEntryView | undefined,
): RoomPromotionTarget {
  return {
    room_id: roomId,
    title: matched?.title ?? roomId,
    revision: matched ? Number(matched.revision) : 1,
    expires_at: matched?.expires_at ?? null,
  };
}

function buildRailRoomList(
  rooms: readonly WorkspaceRoomEntryView[],
  fallbackRoom: FallbackRoomDescriptor,
): readonly RailRoomSummary[] {
  if (rooms.length > 0) {
    return rooms.map((room) => ({
      room_id: room.room_id,
      title: room.title,
      role: room.role,
      ...(room.room_role ? { room_role: room.room_role } : {}),
      ...(room.room_kind ? { room_kind: room.room_kind } : {}),
      ...(room.room_status ? { room_status: room.room_status } : {}),
      ...(room.unread_counts ? { unread_counts: room.unread_counts } : {}),
    }));
  }
  return [
    {
      room_id: fallbackRoom.room_id,
      title: fallbackRoom.title,
      role: "owner",
      room_role: "owner",
      room_kind: "persistent",
      room_status: "active",
    },
  ];
}

function buildDeskRailRooms(
  rooms: readonly WorkspaceRoomEntryView[],
  unreadByRoomId: Readonly<Record<string, RailUnreadCounts>>,
  hasUnsentDraftByRoomId: Readonly<Record<string, boolean>>,
  fallbackRoom: FallbackRoomDescriptor | null,
): readonly DeskRailRoomSummary[] {
  if (rooms.length > 0) {
    return rooms.map((room) => {
      const unread = unreadByRoomId[room.room_id] ?? room.unread_counts;
      const unreadTotal = unread
        ? unread.unread_replies + unread.unread_mentions + unread.unread_approvals
        : 0;
      return {
        room_id: room.room_id,
        title: room.title,
        profile: room.profile,
        room_kind: room.room_kind,
        room_status: room.room_status,
        unread_count: unreadTotal,
        has_draft: Boolean(hasUnsentDraftByRoomId[room.room_id]),
      };
    });
  }
  if (!fallbackRoom) {
    return [];
  }
  return [
    {
      room_id: fallbackRoom.room_id,
      title: fallbackRoom.title,
      profile: fallbackRoom.profile,
      room_kind: "persistent",
      room_status: "active",
    },
  ];
}

interface RoomsWorkspaceRoomViewProps extends SharedRoomsBridgeProps, SharedRuntimeBridgeProps {
  readonly productName: string;
  readonly activeRoomId: string;
  readonly principalId?: string | null;
  readonly deskSnapshot: NightWireWorkspaceSnapshot | null;
  readonly deskSession: NightWireWorkspaceSession | null;
  readonly currentBriefing: WireBriefingArtifact | null;
  readonly briefingVersions: readonly WireBriefingArtifact[];
  readonly currentVerdict: WireVerdictArtifact | null;
  readonly currentLedger: LedgerArtifactView | null;
  readonly currentBook: BookArtifactView | null;
  readonly streamStatus: WorkspaceStreamStatus;
  readonly feedContributions: readonly ThreadContribution[];
  readonly feedTurns: readonly TurnActivityData[];
  readonly feedHistoryVisibleFromSeq: number;
  readonly feedLoaded: boolean;
  readonly onRefreshFeed: () => Promise<void>;
  readonly onRecordCreatedMessage: (result: ComposerMessageCreated) => void;
  readonly onRefreshDesk: () => Promise<unknown>;
  readonly fallbackRoom: FallbackRoomDescriptor;
  readonly baseUrl?: string;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onOpenCreateRoom: () => void;
  readonly onOpenAddBot: () => void;
  readonly onConfigureBot?: (principalOrBotId: string) => void;
  readonly botLoadoutBadgesByPrincipalId?: Readonly<
    Record<string, { readonly internet: boolean; readonly heartbeat: boolean }>
  >;
  readonly onOpenPromoteRoom: (roomId: string) => void;
  readonly onOpenInvite: () => void;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
}

export function buildRoomInspectorBots({
  bots, activeMembers: members, activeRoomDetail: roomDetail, principalId,
  botLoadoutBadgesByPrincipalId, onSetBotPaused,
}: Pick<RoomsWorkspaceRoomViewProps,
  "bots" | "activeMembers" | "activeRoomDetail" | "principalId" |
  "botLoadoutBadgesByPrincipalId" | "onSetBotPaused"
>): BadgeBotSummary[] {
  const canManage = roomDetail?.room.profile === "general" && roomDetail.policy.room_status === "active" &&
    principalId === roomDetail.room.owner_principal_id;
  const activeBotMembers = new Map(members
    .filter(member => member.kind === "bot" && member.status === "active")
    .map(member => [member.principal_id, member]));
  const roomBots = bots.flatMap(bot => {
    const member = activeBotMembers.get(bot.principal_id);
    return member ? [{ bot, member }] : [];
  });
  const responders = roomBots.filter(({ bot, member }) =>
    bot.status === "active" && member.room_role === "member" &&
    member.availability_status !== "paused" && member.availability_status !== "unavailable"
  );
  return roomBots.map(({ bot, member }) => {
    const paused = member.availability_status === "paused";
    const lead = bot.bot_id === "bot_atlas" ||
      roomDetail?.policy.reply_policy.coordinator_principal_id === bot.principal_id;
    const locked = bot.status !== "active" ? "Disabled in this workspace"
      : member.room_role !== "member" ? "Read-only access"
      : lead ? "Always available"
      : !paused && member.availability_status && member.availability_status !== "available"
        ? "Wait for this bot to finish"
      : !paused && responders.length <= 1 ? "Keep one bot available" : undefined;
    return {
      ...bot,
      roomAvailability: {
        paused,
        internet: botLoadoutBadgesByPrincipalId?.[bot.principal_id]?.internet,
        label: member.availability_label ?? (paused ? "Paused" : bot.status === "active" ? "Active" : "Disabled"),
        locked: canManage ? locked : undefined,
        setPaused: canManage && !locked
          ? (value) => onSetBotPaused(roomDetail.room.room_id, bot.principal_id, value, roomDetail.policy.roster_revision)
          : undefined,
      },
    };
  });
}

function RoomsWorkspaceRoomView({
  productName,
  activeRoomId,
  principalId,
  rooms,
  activeRoomDetail,
  activeMembers,
  activeDraftBody,
  activeReadingPosition,
  activePresence,
  unreadByRoomId,
  hasUnsentDraftByRoomId,
  onSelectRoom,
  onUpdateDraftBody,
  onClearDraft,
  onSaveReadingPosition,
  onAdvanceReadState,
  onSetBotPaused,
  bots,
  botAvatarByPrincipalId,
  activeRuns,
  receipts,
  approvals,
  busyRunIds,
  cancelConflictByRunId,
  onDecideApproval,
  onRefreshApprovals,
  onCancelRun,
  onRefreshRuntimeState,
  deskSnapshot: rawDeskSnapshot,
  deskSession,
  currentBriefing,
  briefingVersions,
  currentVerdict,
  currentLedger,
  currentBook,
  streamStatus,
  workspaceMode,
  feedContributions,
  feedTurns,
  feedHistoryVisibleFromSeq,
  feedLoaded,
  onRefreshFeed,
  onRecordCreatedMessage,
  onRefreshDesk,
  fallbackRoom,
  baseUrl,
  privacyTrigger,
  onOpenCreateRoom,
  onOpenAddBot,
  onConfigureBot,
  botLoadoutBadgesByPrincipalId,
  onOpenPromoteRoom,
  onOpenInvite,
  onUpdateRoomReplyPolicy,
  onActiveRoomChange,
}: RoomsWorkspaceRoomViewProps) {
  const activeSummary = rooms.find((room) => room.room_id === activeRoomId) ?? null;
  const activeDetail =
    activeRoomDetail?.room.room_id === activeRoomId ? activeRoomDetail : null;
  const deskSnapshot = rawDeskSnapshot?.room.room_id === activeRoomId ? rawDeskSnapshot : null;

  const activeRoomTitle =
    activeDetail?.room.title ??
    deskSnapshot?.room.title ??
    activeSummary?.title ??
    fallbackRoom.title;
  const activeRoomProfile: "night_wire" | "general" =
    activeDetail?.room.profile ??
    deskSnapshot?.room.profile ??
    activeSummary?.profile ??
    fallbackRoom.profile;
  const activeRoomKind =
    activeDetail?.policy.room_kind ?? activeSummary?.room_kind ?? "persistent";
  const activeRoomStatus =
    activeDetail?.policy.room_status ?? activeSummary?.room_status ?? "active";
  const activeRoomRevision = Number(
    deskSnapshot?.room.revision ??
      activeDetail?.room.revision ??
      activeSummary?.revision ??
      fallbackRoom.revision,
  );
  const activeRoomExpiresAt =
    activeDetail?.policy.expires_at ?? activeSummary?.expires_at ?? null;
  const activePrincipalId =
    deskSession?.principal.principal_id ?? principalId ?? null;

  useEffect(() => {
    onActiveRoomChange?.({
      roomId: activeRoomId,
      roomTitle: activeRoomTitle,
      roomRevision: activeRoomRevision,
      roomExpiresAt: activeRoomExpiresAt,
      principalId: activePrincipalId,
    });
  }, [
    activePrincipalId,
    activeRoomExpiresAt,
    activeRoomId,
    activeRoomRevision,
    activeRoomTitle,
    onActiveRoomChange,
  ]);

  const railRooms = buildRailRoomList(rooms, fallbackRoom);
  const members = mapSnapshotMembers(deskSnapshot, activeMembers);
  const snapshotContributions = mapSnapshotContributions(deskSnapshot);
  const snapshotTurns = mapSnapshotTurns(deskSnapshot);
  const contributions =
    activeRoomProfile === "general" &&
    feedLoaded &&
    (feedContributions.length > 0 || snapshotContributions.length === 0)
      ? mapFeedContributions(feedContributions)
      : snapshotContributions;
  const turns: readonly TurnActivityData[] =
    activeRoomProfile === "general" &&
    feedLoaded &&
    (feedTurns.length > 0 || snapshotTurns.length === 0)
      ? feedTurns
      : snapshotTurns;
  const briefing = mapSnapshotBriefing(currentBriefing);
  const verdict = mapSnapshotVerdict(currentVerdict);
  const ledger = mapSnapshotLedger(currentLedger);
  const book = mapSnapshotBook(currentBook);
  const pins = mapSnapshotPins(deskSnapshot);
  const starters = mapSnapshotStarters(deskSnapshot);
  const evidence = mapSnapshotEvidence(deskSnapshot);
  // A provisional revision can look like a roster change when the real policy arrives.
  const composerPolicy = activeDetail?.policy ?? null;
  const inspectorBots = buildRoomInspectorBots({
    bots, activeMembers: members, activeRoomDetail: activeDetail, principalId: activePrincipalId,
    botLoadoutBadgesByPrincipalId, onSetBotPaused,
  });

  const briefingsById: Record<string, InspectorBriefingData> = {};
  for (const item of briefingVersions) {
    const mapped = mapSnapshotBriefing(item);
    if (mapped) {
      briefingsById[mapped.artifact_id] = mapped;
    }
  }

  const approvalsById: Record<string, CardApprovalRequestSummary> = {};
  for (const approval of approvals) {
    approvalsById[approval.approval_id] = approval;
  }

  return (
    <RoomsWorkspaceLayout
      productName={productName}
      rooms={railRooms}
      activeRoomId={activeRoomId}
      activeRoomTitle={activeRoomTitle}
      activeRoomProfile={activeRoomProfile}
      activeRoomKind={activeRoomKind}
      activeRoomStatus={activeRoomStatus}
      activeRoomMode={deskSnapshot?.mode ?? deskSession?.mode ?? workspaceMode}
      historyVisibleFromSeq={feedHistoryVisibleFromSeq}
      unreadByRoomId={unreadByRoomId}
      hasUnsentDraftByRoomId={hasUnsentDraftByRoomId}
      members={members}
      presence={activePresence}
      contributions={contributions}
      turns={turns}
      briefing={briefing}
      briefingsById={briefingsById}
      verdict={verdict}
      pins={pins}
      approvalsById={approvalsById}
      evidence={evidence}
      ledger={ledger}
      book={book}
      toolReceipts={receipts}
      bots={inspectorBots}
      botAvatarByPrincipalId={botAvatarByPrincipalId}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      onCancelRun={(runId, expectedRevision) =>
        onCancelRun(
          runId,
          expectedRevision !== undefined ? { expected_revision: expectedRevision } : undefined,
        )
      }
      onRefreshRuntimeState={onRefreshRuntimeState}
      onDecideApproval={onDecideApproval}
      onRefreshApproval={onRefreshApprovals}
      composerPolicy={composerPolicy}
      composerStarters={starters}
      composerBaseUrl={baseUrl}
      draftValue={activeDraftBody}
      onDraftChange={(roomId, body) => {
        onUpdateDraftBody(roomId, { body });
        // The composer clears only the submitted draft, never a newer edit.
        if (body === "") void onClearDraft(roomId).catch(() => undefined);
      }}
      onMessageSent={(result) => {
        if (activeRoomProfile === "general") {
          onRecordCreatedMessage(result);
          void onRefreshFeed().catch(() => undefined);
        }
        void onRefreshDesk().catch(() => undefined);
      }}
      readingPosition={activeReadingPosition}
      onSaveReadingPosition={onSaveReadingPosition}
      onAdvanceReadState={(roomId, seq, options) =>
        onAdvanceReadState(roomId, seq, options).then(() => undefined)
      }
      streamStatus={streamStatus}
      privacyTrigger={privacyTrigger}
      dualModeRail={false}
      onSelectRoom={onSelectRoom}
      onOpenCreateRoom={onOpenCreateRoom}
      onOpenAddBot={onOpenAddBot}
      onConfigureBot={onConfigureBot}
      botLoadoutBadgesByPrincipalId={botLoadoutBadgesByPrincipalId}
      onOpenPromoteRoom={onOpenPromoteRoom}
      onOpenInvite={onOpenInvite}
      onUpdateReplyPolicy={
        onUpdateRoomReplyPolicy && activeDetail
          ? (replyPolicy) =>
              onUpdateRoomReplyPolicy(
                activeDetail.room.room_id,
                replyPolicy,
                activeDetail.room.revision,
                activeDetail.policy.policy_revision,
              ).then(() => undefined)
          : undefined
      }
    />
  );
}

interface RoomsWorkspaceRoomHostProps extends SharedRoomsBridgeProps, SharedRuntimeBridgeProps {
  readonly productName: string;
  readonly activeRoomId: string;
  readonly principalId?: string | null;
  readonly initialSnapshot: NightWireWorkspaceSnapshot | null;
  readonly fallbackRoom: FallbackRoomDescriptor;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onOpenCreateRoom: () => void;
  readonly onOpenAddBot: () => void;
  readonly onConfigureBot?: (principalOrBotId: string) => void;
  readonly botLoadoutBadgesByPrincipalId?: Readonly<
    Record<string, { readonly internet: boolean; readonly heartbeat: boolean }>
  >;
  readonly onOpenPromoteRoom: (roomId: string) => void;
  readonly onOpenInvite: () => void;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

function RoomsWorkspaceRoomHost(props: RoomsWorkspaceRoomHostProps) {
  const activeSummary = props.rooms.find((room) => room.room_id === props.activeRoomId) ?? null;
  const activeProfile =
    (props.activeRoomDetail?.room.room_id === props.activeRoomId ? props.activeRoomDetail.room.profile : undefined) ??
    activeSummary?.profile ??
    props.fallbackRoom.profile;

  const desk = useNightWireDesk({
    roomId: props.activeRoomId,
    principalId: props.principalId,
    baseUrl: props.nightWireOptions?.baseUrl,
    initialSnapshot: props.initialSnapshot as Parameters<typeof useNightWireDesk>[0]["initialSnapshot"],
    initialSession: props.nightWireOptions?.initialSession ?? null,
    loadSession: props.nightWireOptions?.loadSession ?? true,
    pollingIntervalMs: props.nightWireOptions?.pollingIntervalMs,
    reconnectDelaysMs: props.nightWireOptions?.reconnectDelaysMs,
    onAuthorizationLost: props.onAuthorizationLost,
  });

  const feed = useRoomConversationFeed({
    roomId: props.activeRoomId,
    enabled: activeProfile === "general",
    baseUrl: props.nightWireOptions?.baseUrl,
  });

  return (
    <RoomsWorkspaceRoomView
      {...props}
      deskSnapshot={desk.snapshot}
      deskSession={desk.session}
      currentBriefing={desk.currentBriefing}
      briefingVersions={desk.briefingVersions}
      currentVerdict={desk.currentVerdict}
      currentLedger={desk.currentLedger}
      currentBook={desk.currentBook}
      streamStatus={activeProfile === "general" ? props.runtimeStreamStatus : desk.streamStatus}
      feedContributions={feed.contributions as readonly ThreadContribution[]}
      feedTurns={feed.turns as readonly TurnActivityData[]}
      feedHistoryVisibleFromSeq={feed.historyVisibleFromSeq}
      feedLoaded={feed.loadedRoomId === props.activeRoomId}
      onRefreshFeed={feed.refresh}
      onRecordCreatedMessage={(result) =>
        feed.recordCreatedMessage(
          result as unknown as Parameters<typeof feed.recordCreatedMessage>[0],
        )
      }
      onRefreshDesk={desk.refresh}
      baseUrl={props.nightWireOptions?.baseUrl}
    />
  );
}

interface MultiRoomWorkspaceViewProps extends SharedRoomsBridgeProps, SharedRuntimeBridgeProps {
  readonly productName: string;
  readonly initialRoomId: string | null;
  readonly initialSnapshot: NonNullable<LastRoomState["snapshot"]> | null;
  readonly initialIsNightWireEnriched: boolean;
  readonly roomsLoading: boolean;
  readonly principalId?: string | null;
  readonly assetState?: ShellAssetState;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
  readonly botCatalog: ExtensionsCatalogSnapshot;
  readonly botLoadoutsByBotId: Readonly<Record<string, BotLoadoutRecord>>;
  readonly onFetchBotLoadout: (botId: string) => Promise<BotLoadoutFullResponse>;
  readonly onSaveBotLoadout: (
    botId: string,
    payload: PutBotLoadoutPayload,
  ) => Promise<BotLoadoutFullResponse>;
  readonly onPulseBotHeartbeat: (
    botId: string,
    roomId?: string | null,
  ) => Promise<HeartbeatPulseResponse>;
  readonly onCreateSkill: (input: UpsertSkillInput) => Promise<CatalogSkillRecord>;
  readonly onDeleteSkill: (id: string) => Promise<void>;
  readonly onCreatePlugin: (input: UpsertPluginInput) => Promise<CatalogPluginRecord>;
  readonly onDeletePlugin: (id: string) => Promise<void>;
  readonly onCreateMcp: (input: UpsertMcpInput) => Promise<CatalogMcpRecord>;
  readonly onDeleteMcp: (id: string) => Promise<void>;
  readonly onDiscoverMcpTools: (id: string) => Promise<McpDiscoverResponse>;
}

function mergeBotAvatarsWithLoadouts(
  localAvatars: Readonly<Record<string, BotCharacterId>>,
  bots: readonly BadgeBotSummary[],
  loadoutsByBotId: Readonly<Record<string, BotLoadoutRecord>>,
): Record<string, BotCharacterId> {
  const merged: Record<string, BotCharacterId> = { ...localAvatars };
  for (const bot of bots) {
    const loadout = loadoutsByBotId[bot.bot_id];
    if (loadout && !merged[bot.principal_id]) {
      merged[bot.principal_id] = loadout.avatar_character;
    }
  }
  return merged;
}

function buildBotLoadoutBadges(
  bots: readonly BadgeBotSummary[],
  loadoutsByBotId: Readonly<Record<string, BotLoadoutRecord>>,
): Record<string, { readonly internet: boolean; readonly heartbeat: boolean }> {
  const badges: Record<string, { readonly internet: boolean; readonly heartbeat: boolean }> = {};
  for (const bot of bots) {
    const loadout = loadoutsByBotId[bot.bot_id];
    if (loadout) {
      badges[bot.principal_id] = {
        internet: loadout.internet_enabled,
        heartbeat: loadout.heartbeat.enabled && loadout.heartbeat.status === "active",
      };
    }
  }
  return badges;
}

function formatCharacterSheetKey(
  mode: "create" | "edit",
  initialBot: BotLoadoutFullResponse | null,
): string {
  return `${mode}-${initialBot?.bot_id ?? "new"}`;
}

function toCreateCharacterLocalInput(payload: CreateCharacterBotPayload): CreateCustomBotPayload {
  return {
    display_name: payload.display_name,
    role: payload.role,
    instructions: payload.instructions,
    model_id: payload.model_id,
    add_to_room: payload.add_to_room,
    avatar_character: payload.avatar_character,
  };
}

function toDeskChiefOptions(entries: readonly AddBotLibraryEntry[]) {
  return entries.map((bot) => ({
    principal_id: bot.principal_id,
    display_name: bot.display_name,
    role: bot.role,
  }));
}

function MultiRoomWorkspaceView({
  productName,
  initialRoomId,
  initialSnapshot,
  initialIsNightWireEnriched,
  roomsLoading,
  principalId,
  rooms,
  activeRoomId,
  activeRoomDetail,
  activeMembers,
  activeDraftBody,
  activeReadingPosition,
  activePresence,
  unreadByRoomId,
  hasUnsentDraftByRoomId,
  onSelectRoom,
  onUpdateDraftBody,
  onClearDraft,
  onSaveReadingPosition,
  onAdvanceReadState,
  onCreateRoom,
  onUpdateRoomReplyPolicy,
  onPromoteRoom,
  onCreateInvitation,
  onAttachBotToRoom,
  onSetBotPaused,
  bots,
  runtimeStreamStatus,
  workspaceMode,
  activeRuns,
  receipts,
  approvals,
  pendingApprovalCount,
  busyRunIds,
  cancelConflictByRunId,
  onDecideApproval,
  onRefreshApprovals,
  onCancelRun,
  onCreateBot,
  onRefreshRuntimeState,
  botAvatarByPrincipalId,
  onSelectBotAvatar,
  assetState,
  nightWireOptions,
  privacyTrigger,
  onActiveRoomChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
  botCatalog,
  botLoadoutsByBotId,
  onFetchBotLoadout,
  onSaveBotLoadout,
  onPulseBotHeartbeat,
  onCreateSkill,
  onDeleteSkill,
  onCreatePlugin,
  onDeletePlugin,
  onCreateMcp,
  onDeleteMcp,
  onDiscoverMcpTools,
}: MultiRoomWorkspaceViewProps) {
  const [createDialogOpen, setCreateDialogOpen] = useState(false);
  const [createDialogMode, setCreateDialogMode] = useState<"create" | "promote">("create");
  const [promotionTarget, setPromotionTarget] = useState<RoomPromotionTarget | null>(null);
  const account = useContext(AccountContext);
  const [inviteDialogOpen, setInviteDialogOpen] = useState(false);
  const [addBotDialogOpen, setAddBotDialogOpen] = useState(false);
  const [characterSheetOpen, setCharacterSheetOpen] = useState(false);
  const [characterSheetMode, setCharacterSheetMode] = useState<"create" | "edit">("create");
  const [editingBotDetail, setEditingBotDetail] = useState<BotLoadoutFullResponse | null>(null);
  const [loadingBotDetail, setLoadingBotDetail] = useState(false);
  const [dialogSubmitting, setDialogSubmitting] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);

  const effectiveActiveRoomId = activeRoomId ?? initialRoomId;
  const activeSummary = rooms.find((room) => room.room_id === effectiveActiveRoomId) ?? null;
  const activeDetail =
    activeRoomDetail?.room.room_id === effectiveActiveRoomId ? activeRoomDetail : null;

  const fallbackRoom =
    initialRoomId !== null && initialSnapshot !== null
      ? createFallbackRoomDescriptor(initialRoomId, initialSnapshot.room)
      : null;

  const activeProfile: "night_wire" | "general" =
    activeDetail?.room.profile ??
    activeSummary?.profile ??
    (effectiveActiveRoomId !== null && effectiveActiveRoomId === initialRoomId && fallbackRoom
      ? fallbackRoom.profile
      : "general");

  const isSameInitialRoom =
    initialRoomId !== null && effectiveActiveRoomId === initialRoomId;
  const initialHasLegacyContent =
    initialSnapshot !== null &&
    (initialSnapshot.contributions.length > 0 || initialSnapshot.artifacts.length > 0);
  const useNightWireDeskLayout =
    effectiveActiveRoomId !== null &&
    activeProfile === "night_wire" &&
    (isSameInitialRoom ? initialIsNightWireEnriched || !initialHasLegacyContent : true);
  const useBaselineFallbackShell =
    effectiveActiveRoomId !== null &&
    activeProfile === "night_wire" &&
    isSameInitialRoom &&
    !initialIsNightWireEnriched &&
    initialHasLegacyContent &&
    initialSnapshot !== null;

  useEffect(() => {
    onPendingApprovalCountChange?.(pendingApprovalCount);
  }, [onPendingApprovalCountChange, pendingApprovalCount]);

  useEffect(() => {
    if (!useBaselineFallbackShell || initialRoomId === null || initialSnapshot === null) {
      return;
    }
    onActiveRoomChange?.({
      roomId: initialRoomId,
      roomTitle: initialSnapshot.room.title,
      roomRevision: initialSnapshot.room.revision,
      roomExpiresAt: null,
      principalId: principalId ?? null,
    });
  }, [
    initialRoomId,
    initialSnapshot,
    onActiveRoomChange,
    principalId,
    useBaselineFallbackShell,
  ]);

  const handleOpenCreateRoom = () => {
    setDialogError(null);
    setPromotionTarget(null);
    setCreateDialogMode("create");
    setCreateDialogOpen(true);
  };

  const handleOpenPromoteRoom = (roomId: string) => {
    const matched = rooms.find((room) => room.room_id === roomId);
    setDialogError(null);
    setPromotionTarget(createPromotionTarget(roomId, matched));
    setCreateDialogMode("promote");
    setCreateDialogOpen(true);
  };

  const handleCreateRoomSubmit = async (request: RoomCreatePayload) => {
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      const created = await onCreateRoom(request);
      setCreateDialogOpen(false);
      onSelectRoom(created.room.room_id);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not create room.");
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handlePromoteRoomSubmit = async (roomId: string, request: RoomPromotePayload) => {
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      await onPromoteRoom(roomId, request);
      setCreateDialogOpen(false);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not promote room.");
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handleCreateInvitation = async (request: InviteCreatePayload) => {
    if (!effectiveActiveRoomId) {
      return;
    }
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      await onCreateInvitation(effectiveActiveRoomId, request);
      setInviteDialogOpen(false);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not send invitation.");
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handleAddBotToRoom = async (bot: AddBotLibraryEntry) => {
    if (!effectiveActiveRoomId) {
      return;
    }
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      await onAttachBotToRoom(
        effectiveActiveRoomId,
        bot.principal_id,
        activeDetail?.policy.roster_revision,
      );
      await onRefreshRuntimeState();
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not add bot to room.");
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handleCreateCustomBot = async (payload: CreateCustomBotPayload) => {
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      const created = await onCreateBot(toCreateLocalBotInput(payload));
      onSelectBotAvatar(created.principal_id, payload.avatar_character);
      if (payload.add_to_room && effectiveActiveRoomId) {
        await onAttachBotToRoom(
          effectiveActiveRoomId,
          created.principal_id,
          activeDetail?.policy.roster_revision,
        );
      }
      await onRefreshRuntimeState();
      if (payload.add_to_room) {
        setAddBotDialogOpen(false);
      }
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not create bot.");
      throw error;
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handleOpenConfigureBot = async (principalOrBotId: string) => {
    const matched = bots.find(
      (b) => b.bot_id === principalOrBotId || b.principal_id === principalOrBotId,
    );
    const targetBotId = matched?.bot_id ?? principalOrBotId;
    setDialogError(null);
    setCharacterSheetMode("edit");
    setEditingBotDetail(null);
    setLoadingBotDetail(true);
    setCharacterSheetOpen(true);
    try {
      const full = await onFetchBotLoadout(targetBotId);
      setEditingBotDetail(full);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not load bot settings.");
    } finally {
      setLoadingBotDetail(false);
    }
  };

  const handleOpenCharacterCreator = () => {
    setDialogError(null);
    setEditingBotDetail(null);
    setLoadingBotDetail(false);
    setCharacterSheetMode("create");
    setCharacterSheetOpen(true);
  };

  const handleSaveCharacterBot = async (botId: string, payload: PutBotLoadoutPayload) => {
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      const saved = await onSaveBotLoadout(botId, payload);
      if (payload.avatar_character) {
        onSelectBotAvatar(saved.principal_id, payload.avatar_character);
      }
      await onRefreshRuntimeState();
      setCharacterSheetOpen(false);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not save bot settings.");
      throw error;
    } finally {
      setDialogSubmitting(false);
    }
  };

  const handleCreateCharacterBot = async (payload: CreateCharacterBotPayload) => {
    setDialogSubmitting(true);
    setDialogError(null);
    try {
      const created = await onCreateBot(toCreateLocalBotInput(toCreateCharacterLocalInput(payload)));
      await onSaveBotLoadout(created.bot_id, payload.loadout);
      onSelectBotAvatar(created.principal_id, payload.avatar_character);
      if (payload.add_to_room && effectiveActiveRoomId) {
        await onAttachBotToRoom(
          effectiveActiveRoomId,
          created.principal_id,
          activeDetail?.policy.roster_revision,
        );
      }
      await onRefreshRuntimeState();
      setCharacterSheetOpen(false);
    } catch (error) {
      setDialogError(error instanceof Error ? error.message : "Could not create bot.");
      throw error;
    } finally {
      setDialogSubmitting(false);
    }
  };

  const mergedBotAvatarByPrincipalId = mergeBotAvatarsWithLoadouts(
    botAvatarByPrincipalId,
    bots,
    botLoadoutsByBotId,
  );
  const botLoadoutBadgesByPrincipalId = buildBotLoadoutBadges(bots, botLoadoutsByBotId);

  const handleSelectAvatarAndPersist = (principalId: string, characterId: BotCharacterId) => {
    onSelectBotAvatar(principalId, characterId);
    const matched = bots.find((b) => b.principal_id === principalId);
    if (matched) {
      void onSaveBotLoadout(matched.bot_id, { avatar_character: characterId }).catch(
        () => undefined,
      );
    }
  };

  const addBotLibraryEntries: AddBotLibraryEntry[] = bots.map(mapBotSummaryToLibraryEntry);
  const activeMemberPrincipalIds = activeMembers
    .filter((m) => m.status === "active")
    .map((m) => m.principal_id);
  const defaultBotModelId =
    bots[0]?.definition.model_selection.model_id ?? "local-configured";

  const deskRailRooms = buildDeskRailRooms(
    rooms,
    unreadByRoomId,
    hasUnsentDraftByRoomId,
    fallbackRoom,
  );

  const resolvedFallbackRoom =
    fallbackRoom ??
    (effectiveActiveRoomId !== null
      ? createSummaryFallbackRoomDescriptor(
          effectiveActiveRoomId,
          activeDetail?.room.title ?? activeSummary?.title ?? effectiveActiveRoomId,
          activeProfile,
          Number(activeDetail?.room.revision ?? activeSummary?.revision ?? 1),
        )
      : null);

  return (
    <>
      {effectiveActiveRoomId === null ? (
        roomsLoading ? (
          <NightWireShell
            productName={productName}
            state={{ status: "loading", roomId: null, snapshot: null, notice: null }}
            assetState={assetState}
            privacyTrigger={privacyTrigger}
          />
        ) : (
          <RoomsWorkspaceLayout
            productName={productName}
            rooms={[]}
            activeRoomId={null}
            activeRoomTitle="Choose or create a room"
            activeRoomProfile="general"
            activeRoomKind="persistent"
            activeRoomStatus="active"
            activeRoomMode="synthetic"
            members={[]}
            contributions={[]}
            evidence={[]}
            onSelectRoom={onSelectRoom}
            onOpenCreateRoom={handleOpenCreateRoom}
            privacyTrigger={privacyTrigger}
          />
        )
      ) : useBaselineFallbackShell && initialRoomId !== null && initialSnapshot !== null ? (
        <NightWireShell
          productName={productName}
          state={{
            status: "ready",
            roomId: initialRoomId,
            snapshot: initialSnapshot,
            notice: null,
          }}
          assetState={assetState}
          privacyTrigger={privacyTrigger}
        />
      ) : useNightWireDeskLayout ? (
        <NightWireWorkspace
          productName={productName}
          roomId={effectiveActiveRoomId}
          principalId={principalId}
          initialSnapshot={
            isSameInitialRoom &&
            initialRoomId !== null &&
            initialSnapshot !== null &&
            isNightWireWorkspaceSnapshot(initialSnapshot, initialRoomId)
              ? initialSnapshot
              : null
          }
          assetState={assetState}
          privacyTrigger={privacyTrigger}
          rooms={deskRailRooms}
          onSelectRoom={onSelectRoom}
          onOpenCreateRoom={handleOpenCreateRoom}
          bots={bots}
          activeRuns={activeRuns}
          busyRunIds={busyRunIds}
          cancelConflictByRunId={cancelConflictByRunId}
          onCancelRun={(runId, expectedRevision) =>
            onCancelRun(
              runId,
              expectedRevision !== undefined ? { expected_revision: expectedRevision } : undefined,
            )
          }
          onRefreshRuntimeState={onRefreshRuntimeState}
          onActiveRoomChange={onActiveRoomChange}
          onAuthorizationLost={onAuthorizationLost}
          baseUrl={nightWireOptions?.baseUrl}
          initialSession={nightWireOptions?.initialSession}
          loadSession={nightWireOptions?.loadSession ?? true}
          pollingIntervalMs={nightWireOptions?.pollingIntervalMs}
          reconnectDelaysMs={nightWireOptions?.reconnectDelaysMs}
          panelErrors={nightWireOptions?.panelErrors}
          retryingPanels={nightWireOptions?.retryingPanels}
          onRetryPanel={nightWireOptions?.onRetryPanel}
        />
      ) : (
        <RoomsWorkspaceRoomHost
          productName={productName}
          activeRoomId={effectiveActiveRoomId}
          principalId={principalId}
          initialSnapshot={
            isSameInitialRoom &&
            initialRoomId !== null &&
            initialSnapshot !== null &&
            isNightWireWorkspaceSnapshot(initialSnapshot, initialRoomId)
              ? initialSnapshot
              : null
          }
          rooms={rooms}
          activeRoomDetail={activeRoomDetail}
          activeMembers={activeMembers}
          activeDraftBody={activeDraftBody}
          activeReadingPosition={activeReadingPosition}
          activePresence={activePresence}
          unreadByRoomId={unreadByRoomId}
          hasUnsentDraftByRoomId={hasUnsentDraftByRoomId}
          onSelectRoom={onSelectRoom}
          onUpdateDraftBody={onUpdateDraftBody}
          onClearDraft={onClearDraft}
          onSaveReadingPosition={onSaveReadingPosition}
          onAdvanceReadState={onAdvanceReadState}
          onCreateRoom={onCreateRoom}
          onUpdateRoomReplyPolicy={onUpdateRoomReplyPolicy}
          onPromoteRoom={onPromoteRoom}
          onCreateInvitation={onCreateInvitation}
          onAttachBotToRoom={onAttachBotToRoom}
          onSetBotPaused={onSetBotPaused}
          bots={bots}
          runtimeStreamStatus={runtimeStreamStatus}
          workspaceMode={workspaceMode}
          activeRuns={activeRuns}
          receipts={receipts}
          approvals={approvals}
          pendingApprovalCount={pendingApprovalCount}
          busyRunIds={busyRunIds}
          cancelConflictByRunId={cancelConflictByRunId}
          onDecideApproval={onDecideApproval}
          onRefreshApprovals={onRefreshApprovals}
          onCancelRun={onCancelRun}
          onCreateBot={onCreateBot}
          onRefreshRuntimeState={onRefreshRuntimeState}
          botAvatarByPrincipalId={mergedBotAvatarByPrincipalId}
          onSelectBotAvatar={handleSelectAvatarAndPersist}
          fallbackRoom={
            resolvedFallbackRoom ??
            createSummaryFallbackRoomDescriptor(
              effectiveActiveRoomId,
              effectiveActiveRoomId,
              activeProfile,
              1,
            )
          }
          nightWireOptions={nightWireOptions}
          privacyTrigger={privacyTrigger}
          onOpenCreateRoom={handleOpenCreateRoom}
          onOpenAddBot={() => {
            setDialogError(null);
            setAddBotDialogOpen(true);
          }}
          onConfigureBot={(id) => void handleOpenConfigureBot(id)}
          botLoadoutBadgesByPrincipalId={botLoadoutBadgesByPrincipalId}
          onOpenPromoteRoom={handleOpenPromoteRoom}
          onOpenInvite={() => {
            if (account) return account.open(effectiveActiveRoomId ?? undefined, true);
            setDialogError(null);
            setInviteDialogOpen(true);
          }}
          onActiveRoomChange={onActiveRoomChange}
          onAuthorizationLost={onAuthorizationLost}
        />
      )}

      <AddBotDialog
        open={addBotDialogOpen}
        roomTitle={
          activeDetail?.room.title ??
          activeSummary?.title ??
          resolvedFallbackRoom?.title ??
          "Room"
        }
        bots={addBotLibraryEntries}
        activeMemberPrincipalIds={activeMemberPrincipalIds}
        botAvatarByPrincipalId={mergedBotAvatarByPrincipalId}
        onSelectBotAvatar={handleSelectAvatarAndPersist}
        botLoadoutsByBotId={botLoadoutsByBotId}
        defaultModelId={defaultBotModelId}
        submitting={dialogSubmitting}
        error={dialogError}
        onClose={() => setAddBotDialogOpen(false)}
        onAddBotToRoom={handleAddBotToRoom}
        onCreateBot={handleCreateCustomBot}
        onConfigureBot={(botId) => void handleOpenConfigureBot(botId)}
        onOpenCharacterCreator={handleOpenCharacterCreator}
      />

      <BotCharacterSheetModal
        key={formatCharacterSheetKey(characterSheetMode, editingBotDetail)}
        open={characterSheetOpen}
        mode={characterSheetMode}
        roomTitle={
          activeDetail?.room.title ??
          activeSummary?.title ??
          resolvedFallbackRoom?.title ??
          "Room"
        }
        activeRoomId={effectiveActiveRoomId}
        defaultModelId={defaultBotModelId}
        initialBot={editingBotDetail}
        catalog={botCatalog}
        loadingInitial={loadingBotDetail}
        submitting={dialogSubmitting}
        error={dialogError}
        onClose={() => setCharacterSheetOpen(false)}
        onCreateBot={handleCreateCharacterBot}
        onSaveBot={handleSaveCharacterBot}
        onApplyInternet={onSaveBotLoadout}
        onPulseHeartbeat={onPulseBotHeartbeat}
        onCreateSkill={onCreateSkill}
        onDeleteSkill={onDeleteSkill}
        onCreatePlugin={onCreatePlugin}
        onDeletePlugin={onDeletePlugin}
        onCreateMcp={onCreateMcp}
        onDeleteMcp={onDeleteMcp}
        onDiscoverMcp={onDiscoverMcpTools}
      />

      <RoomCreateDialog
        open={createDialogOpen}
        mode={createDialogMode}
        deskChiefOptions={toDeskChiefOptions(addBotLibraryEntries)}
        promotionTarget={promotionTarget}
        submitting={dialogSubmitting}
        error={dialogError}
        onClose={() => setCreateDialogOpen(false)}
        onCreateRoom={handleCreateRoomSubmit}
        onPromoteRoom={handlePromoteRoomSubmit}
      />

      <RoomInviteDialog
        open={inviteDialogOpen}
        mode="create"
        roomTitle={
          activeDetail?.room.title ??
          activeSummary?.title ??
          resolvedFallbackRoom?.title ??
          "Room"
        }
        rosterRevision={activeDetail?.policy.roster_revision ?? 1}
        submitting={dialogSubmitting}
        error={dialogError}
        onClose={() => setInviteDialogOpen(false)}
        onCreateInvitation={handleCreateInvitation}
      />
    </>
  );
}

interface MultiRoomRuntimeHostProps extends SharedRoomsBridgeProps {
  readonly productName: string;
  readonly initialRoomId: string | null;
  readonly initialSnapshot: NonNullable<LastRoomState["snapshot"]> | null;
  readonly initialIsNightWireEnriched: boolean;
  readonly roomsLoading: boolean;
  readonly principalId?: string | null;
  readonly assetState?: ShellAssetState;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

function MultiRoomRuntimeHost(props: MultiRoomRuntimeHostProps) {
  const activeRoomId = props.activeRoomId ?? props.initialRoomId;
  const activeSummary = props.rooms.find((room) => room.room_id === activeRoomId);
  const activeProfile =
    (props.activeRoomDetail?.room.room_id === props.activeRoomId ? props.activeRoomDetail.room.profile : undefined) ??
    activeSummary?.profile ??
    (activeRoomId !== null && activeRoomId === props.initialRoomId && props.initialSnapshot
      ? props.initialSnapshot.room.profile
      : "general");
  const useRoomsStream = activeRoomId !== null && activeProfile === "general";

  const runtimeState = useRuntimeControls({
    roomId: activeRoomId,
    baseUrl: props.nightWireOptions?.baseUrl,
    autoLoad: activeRoomId !== null,
    autoConnectStream: useRoomsStream,
    onAuthorizationLost: props.onAuthorizationLost,
  });
  const botAvatars = useBotAvatars();
  const botExtensions = useBotExtensions(true);

  return (
    <MultiRoomWorkspaceView
      {...props}
      bots={runtimeState.bots}
      runtimeStreamStatus={runtimeState.streamStatus}
      workspaceMode={props.nightWireOptions?.initialSession?.mode ??
        (props.initialSnapshot?.mode === "live" || props.initialSnapshot?.mode === "synthetic"
          ? props.initialSnapshot.mode : undefined)}
      activeRuns={runtimeState.runs}
      receipts={runtimeState.receipts}
      approvals={runtimeState.approvals}
      pendingApprovalCount={runtimeState.pendingApprovalCount}
      busyRunIds={runtimeState.busyRunIds}
      cancelConflictByRunId={runtimeState.conflictByRunId}
      onDecideApproval={runtimeState.decideApproval}
      onRefreshApprovals={runtimeState.refreshApprovals}
      onCancelRun={runtimeState.cancelRun}
      onCreateBot={runtimeState.createLocalBot}
      onRefreshRuntimeState={runtimeState.refresh}
      botAvatarByPrincipalId={botAvatars.avatarByPrincipalId}
      onSelectBotAvatar={botAvatars.setBotAvatar}
      botCatalog={botExtensions.catalog}
      botLoadoutsByBotId={botExtensions.loadoutsByBotId}
      onFetchBotLoadout={botExtensions.fetchBotLoadout}
      onSaveBotLoadout={botExtensions.saveBotLoadout}
      onPulseBotHeartbeat={botExtensions.pulseBotHeartbeat}
      onCreateSkill={botExtensions.createSkill}
      onDeleteSkill={botExtensions.deleteSkill}
      onCreatePlugin={botExtensions.createPlugin}
      onDeletePlugin={botExtensions.deletePlugin}
      onCreateMcp={botExtensions.createMcp}
      onDeleteMcp={botExtensions.deleteMcp}
      onDiscoverMcpTools={botExtensions.discoverMcpTools}
    />
  );
}

interface MultiRoomWorkspaceHostProps {
  readonly productName: string;
  readonly initialRoomId: string | null;
  readonly initialSnapshot: NonNullable<LastRoomState["snapshot"]> | null;
  readonly initialIsNightWireEnriched: boolean;
  readonly principalId?: string | null;
  readonly resolvedPrincipalId: string | null;
  readonly sessionPrincipalId: string | null;
  readonly assetState?: ShellAssetState;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

function MultiRoomWorkspaceHost({
  productName,
  initialRoomId,
  initialSnapshot,
  initialIsNightWireEnriched,
  principalId,
  resolvedPrincipalId,
  sessionPrincipalId,
  assetState,
  nightWireOptions,
  privacyTrigger,
  onActiveRoomChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
}: MultiRoomWorkspaceHostProps) {
  const roomsPrincipalId =
    principalId === null
      ? null
      : (principalId ??
        nightWireOptions?.initialSession?.principal.principal_id ??
        resolvedPrincipalId ??
        sessionPrincipalId ??
        null);
  const deskPrincipalId: string | null | undefined =
    principalId === null ? null : (roomsPrincipalId ?? undefined);

  const roomsState = useRoomsWorkspace({
    principalId: roomsPrincipalId,
    baseUrl: nightWireOptions?.baseUrl,
    initialActiveRoomId: initialRoomId ?? undefined,
    autoLoad: true,
    onAuthorizationLost,
  });

  return (
    <MultiRoomRuntimeHost
      productName={productName}
      initialRoomId={initialRoomId}
      initialSnapshot={initialSnapshot}
      initialIsNightWireEnriched={initialIsNightWireEnriched}
      roomsLoading={roomsState.loading}
      principalId={deskPrincipalId}
      rooms={roomsState.rooms}
      activeRoomId={roomsState.activeRoomId}
      activeRoomDetail={roomsState.activeRoomDetail}
      activeMembers={roomsState.activeMembers}
      activeDraftBody={roomsState.activeDraft.body}
      activeReadingPosition={roomsState.activeReadingPosition}
      activePresence={roomsState.activePresence}
      unreadByRoomId={roomsState.unreadByRoomId}
      hasUnsentDraftByRoomId={roomsState.hasUnsentDraftByRoomId}
      onSelectRoom={roomsState.selectRoom}
      onUpdateDraftBody={roomsState.updateDraft}
      onClearDraft={roomsState.clearDraft}
      onSaveReadingPosition={roomsState.saveReadingPosition}
      onAdvanceReadState={roomsState.advanceReadState}
      onCreateRoom={roomsState.createRoom}
      onUpdateRoomReplyPolicy={roomsState.updateRoomReplyPolicy}
      onPromoteRoom={roomsState.promoteRoom}
      onCreateInvitation={roomsState.createInvitation}
      onAttachBotToRoom={roomsState.attachBotToRoom}
      onSetBotPaused={roomsState.setBotPaused}
      assetState={assetState}
      nightWireOptions={nightWireOptions}
      privacyTrigger={privacyTrigger}
      onActiveRoomChange={onActiveRoomChange}
      onPendingApprovalCountChange={onPendingApprovalCountChange}
      onAuthorizationLost={onAuthorizationLost}
    />
  );
}

interface MultiRoomPrincipalResolverProps {
  readonly productName: string;
  readonly initialRoomId: string | null;
  readonly initialSnapshot: NonNullable<LastRoomState["snapshot"]> | null;
  readonly initialIsNightWireEnriched: boolean;
  readonly principalId?: string | null;
  readonly resolvedPrincipalId: string | null;
  readonly assetState?: ShellAssetState;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

function MultiRoomPrincipalResolver({
  productName,
  initialRoomId,
  initialSnapshot,
  initialIsNightWireEnriched,
  principalId,
  resolvedPrincipalId,
  assetState,
  nightWireOptions,
  privacyTrigger,
  onActiveRoomChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
}: MultiRoomPrincipalResolverProps) {
  const [sessionPrincipalId, setSessionPrincipalId] = useState<string | null>(null);

  const handleActiveRoomChange = useCallback(
    (context: ActiveRoomContext) => {
      if (context.principalId !== null) {
        setSessionPrincipalId((current) =>
          current === context.principalId ? current : context.principalId,
        );
      }
      onActiveRoomChange?.(context);
    },
    [onActiveRoomChange],
  );

  return (
    <MultiRoomWorkspaceHost
      productName={productName}
      initialRoomId={initialRoomId}
      initialSnapshot={initialSnapshot}
      initialIsNightWireEnriched={initialIsNightWireEnriched}
      principalId={principalId}
      resolvedPrincipalId={resolvedPrincipalId}
      sessionPrincipalId={sessionPrincipalId}
      assetState={assetState}
      nightWireOptions={nightWireOptions}
      privacyTrigger={privacyTrigger}
      onActiveRoomChange={handleActiveRoomChange}
      onPendingApprovalCountChange={onPendingApprovalCountChange}
      onAuthorizationLost={onAuthorizationLost}
    />
  );
}

export function TerminalQAppView({
  productName,
  state,
  assetState,
  nightWireOptions,
  enableMultiRoom = false,
  principalId,
  resolvedPrincipalId = null,
  privacyTrigger,
  onActiveRoomChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
}: TerminalQAppViewProps) {
  if (
    enableMultiRoom &&
    (state.status === "ready" || state.status === "empty" || state.status === "unavailable")
  ) {
    const initialRoomId = state.status === "ready" ? state.roomId : null;
    const initialSnapshot = state.status === "ready" ? state.snapshot : null;
    const isEnriched =
      initialRoomId !== null && initialSnapshot !== null
        ? isNightWireWorkspaceSnapshot(initialSnapshot, initialRoomId)
        : false;
    return (
      <MultiRoomPrincipalResolver
        productName={productName}
        initialRoomId={initialRoomId}
        initialSnapshot={initialSnapshot}
        initialIsNightWireEnriched={isEnriched}
        principalId={principalId}
        resolvedPrincipalId={resolvedPrincipalId}
        assetState={assetState}
        nightWireOptions={nightWireOptions}
        privacyTrigger={privacyTrigger}
        onActiveRoomChange={onActiveRoomChange}
        onPendingApprovalCountChange={onPendingApprovalCountChange}
        onAuthorizationLost={onAuthorizationLost}
      />
    );
  }

  if (state.status === "ready") {
    if (isNightWireWorkspaceSnapshot(state.snapshot, state.roomId)) {
      return (
        <NightWireWorkspace
          productName={productName}
          roomId={state.roomId}
          principalId={principalId}
          initialSnapshot={state.snapshot}
          assetState={assetState}
          privacyTrigger={privacyTrigger}
          onActiveRoomChange={onActiveRoomChange}
          onAuthorizationLost={onAuthorizationLost}
          baseUrl={nightWireOptions?.baseUrl}
          initialSession={nightWireOptions?.initialSession}
          loadSession={nightWireOptions?.loadSession ?? true}
          pollingIntervalMs={nightWireOptions?.pollingIntervalMs}
          reconnectDelaysMs={nightWireOptions?.reconnectDelaysMs}
          panelErrors={nightWireOptions?.panelErrors}
          retryingPanels={nightWireOptions?.retryingPanels}
          onRetryPanel={nightWireOptions?.onRetryPanel}
        />
      );
    }
  }

  return (
    <NightWireShell
      productName={productName}
      state={state}
      assetState={assetState}
      privacyTrigger={privacyTrigger}
    />
  );
}

export interface TerminalQAppProps {
  readonly productName: string;
  readonly nightWireOptions?: NightWireAppOptions;
  readonly enableMultiRoom?: boolean;
  readonly principalId?: string | null;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly onActiveRoomChange?: (context: ActiveRoomContext) => void;
  readonly onPendingApprovalCountChange?: (count: number) => void;
  readonly onAuthorizationLost?: (reason: AppAuthorizationLossReason) => void;
}

interface TerminalQAppHostProps extends TerminalQAppProps {
  readonly resolvedPrincipalId: string | null;
  readonly onResolvedPrincipal: (principalId: string | null) => void;
}

function TerminalQAppHost({
  productName,
  nightWireOptions,
  enableMultiRoom = false,
  principalId,
  resolvedPrincipalId,
  onResolvedPrincipal,
  privacyTrigger,
  onActiveRoomChange,
  onPendingApprovalCountChange,
  onAuthorizationLost,
}: TerminalQAppHostProps) {
  const state = useLastRoom({
    principalId,
    onAuthorizationLost,
    onResolvedPrincipal,
  });
  const assetState = useShellAssets();
  return (
    <TerminalQAppView
      productName={productName}
      state={state}
      assetState={assetState}
      nightWireOptions={nightWireOptions}
      enableMultiRoom={enableMultiRoom}
      principalId={principalId}
      resolvedPrincipalId={resolvedPrincipalId}
      privacyTrigger={privacyTrigger}
      onActiveRoomChange={onActiveRoomChange}
      onPendingApprovalCountChange={onPendingApprovalCountChange}
      onAuthorizationLost={onAuthorizationLost}
    />
  );
}

export function TerminalQApp(props: TerminalQAppProps) {
  const [resolvedPrincipalId, setResolvedPrincipalId] = useState<string | null>(null);
  return (
    <TerminalQAppHost
      {...props}
      resolvedPrincipalId={resolvedPrincipalId}
      onResolvedPrincipal={setResolvedPrincipalId}
    />
  );
}
