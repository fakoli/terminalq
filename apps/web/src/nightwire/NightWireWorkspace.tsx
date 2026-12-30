import "../styles/tokens.css";
import "./desk-rail.css";
import "./wire.css";
import "./side-rail.css";
import "./layout.css";

import { useEffect, useId, useRef, useState } from "react";
import type { KeyboardEvent } from "react";

import type { MastheadPrivacyTriggerProps } from "../AppPrivacyController";
import {
  BotCapabilityBadge,
  type BadgeBotSummary,
  type BadgeCancelConflictNotice,
  type BadgeRuntimeBotRun,
} from "../components/BotCapabilityBadge";
import type { ShellAssetState } from "../hooks/useShellAssets";
import { AskZone } from "./AskZone";
import { BookPanel, type BookArtifactView } from "./BookPanel";
import { BriefingHistoryBar } from "./BriefingHistoryBar";
import { DeskRail, type DeskRailRoomSummary } from "./DeskRail";
import { DispatchStack } from "./DispatchStack";
import { LedeCard, QuestionBlock, WireTopBar } from "./LedeCard";
import { LedgerPanel, type LedgerArtifactView } from "./LedgerPanel";
import {
  MandatePanel,
  type MandateArtifactView,
  type MandateUpdatePatch,
  type MandateUpdateResultView,
} from "./MandatePanel";
import { Masthead, type DeskPanel } from "./Masthead";
import { BotIcon, OverviewIcon } from "../components/Icons";
import { BotAvatar } from "../components/BotAvatar";
import type {
  MandateUpdateRequest as ApiMandateUpdateRequest,
  RoomSnapshot as ApiRoomSnapshot,
  Session as ApiSession,
  SubmissionRequest as ApiSubmissionRequest,
  SubmissionResult as ApiSubmissionResult,
} from "./api";
import {
  buildAskSubmitPayload,
  mandateSummaryText,
  matchVerdictForBriefing,
  type AskZoneSubmitPayload,
  type WireBriefingArtifact,
  type WireCollapsedThreadSummary,
  type WireContribution,
  type WireEvidenceItem,
  type WireFilingProgress,
  type WireParticipant,
  type WireProblem,
  type WireProblemFieldError,
  type WireRebriefComparisonSummary,
  type WireRoomPin,
  type WireSnapshotCounts,
  type WireStarterPrompt,
  type WireVerdictArtifact,
} from "./mentions";
import {
  ConveningState,
  FirstPaintSkeleton,
  IdleDeskState,
  PanelErrorCard,
  RebriefingNotice,
  ScopeSheetCard,
  ThreadErrorCard,
  WorkspaceUnavailableState,
} from "./states";
import {
  useNightWireDesk,
  type NightWireAuthorizationLossReason,
  type NightWireDeskState,
  type NightWireDeskStatus,
} from "./useNightWireDesk";

export interface NightWireActiveRoomContext {
  readonly roomId: string | null;
  readonly roomTitle: string | null;
  readonly roomRevision: number;
  readonly roomExpiresAt: string | null;
  readonly principalId: string | null;
}

export type NightWireIsolatedPanelKey = "mandate" | "book" | "ledger";
type AnnouncementTopic = NightWireIsolatedPanelKey | "filing" | "filter" | "history" | "mandate-summary";
export type NightWirePanelErrors = Partial<Record<NightWireIsolatedPanelKey, WireProblem>>;
export type NightWireRetryingPanels = Partial<Record<NightWireIsolatedPanelKey, boolean>>;

export interface NightWireWorkspaceRoomDescriptor {
  readonly room_id: string;
  readonly title: string;
  readonly profile: "night_wire" | "general";
  readonly owner_principal_id: string;
  readonly revision: number;
  readonly created_at: string;
}

export interface NightWireWorkspaceWatermark {
  readonly event_seq: number;
  readonly captured_at: string;
}

export interface NightWireWatchlistItemView {
  readonly item_id: string;
  readonly symbol: string;
  readonly label: string;
  readonly observation_display: string;
  readonly status_label: string;
  readonly note: string;
  readonly observation_time: string;
  readonly evidence_ids: string[];
}

export interface NightWireWatchlistArtifactView {
  readonly artifact_id: string;
  readonly room_id: string;
  readonly kind: "watchlist";
  readonly revision: number;
  readonly created_at: string;
  readonly items: NightWireWatchlistItemView[];
  readonly status: "current" | "superseded";
}

export type NightWireWorkspaceArtifact =
  | WireBriefingArtifact
  | MandateArtifactView
  | BookArtifactView
  | LedgerArtifactView
  | WireVerdictArtifact
  | NightWireWatchlistArtifactView;

export interface NightWireWorkspaceSnapshot {
  readonly room: NightWireWorkspaceRoomDescriptor;
  readonly mode: "synthetic" | "live";
  readonly synthetic: boolean;
  readonly revision: number;
  readonly watermark: NightWireWorkspaceWatermark;
  readonly participants: readonly WireParticipant[];
  readonly contributions: readonly WireContribution[];
  readonly artifacts: readonly NightWireWorkspaceArtifact[];
  readonly evidence: readonly WireEvidenceItem[];
  readonly counts: WireSnapshotCounts;
  readonly filing?: WireFilingProgress;
  readonly starters?: readonly WireStarterPrompt[];
  readonly thread_summaries?: readonly WireCollapsedThreadSummary[];
  readonly pins?: readonly WireRoomPin[];
  readonly rebrief_comparisons?: readonly WireRebriefComparisonSummary[];
  readonly generated_at: string;
}

export interface NightWireWorkspaceSession {
  readonly session_id: string;
  readonly principal: {
    readonly principal_id: string;
    readonly kind: "human" | "bot";
    readonly display_name: string;
    readonly handle?: string;
    readonly role: "owner" | "member" | "bot";
    readonly owner_principal_id: string | null;
  };
  readonly mode: "synthetic" | "live";
  readonly issued_at: string;
  readonly expires_at: string;
}

export interface NightWireSubmissionRequestView {
  readonly prompt: string;
  readonly idempotency_key: string;
  readonly expected_revision?: number;
  readonly starter_id?: string | null;
  readonly addressed_principal_ids?: string[];
}

export interface NightWirePrincipalSummaryView {
  readonly principal_id: string;
  readonly kind: "human" | "bot";
  readonly display_name: string;
  readonly handle?: string;
}

export interface NightWireDispatchSummaryView {
  readonly contribution_id: string;
  readonly author: NightWirePrincipalSummaryView;
  readonly title: string;
  readonly summary: string;
  readonly stance: "supports" | "challenges" | "neutral";
}

export interface NightWireSubmissionResultView {
  readonly submission_id: string;
  readonly room_id: string;
  readonly status: "filed" | "unsupported";
  readonly scope_explanation: string | null;
  readonly revision: number;
  readonly filing: WireFilingProgress;
  readonly dispatches: readonly NightWireDispatchSummaryView[];
  readonly artifact_ids: readonly string[];
  readonly lede: string | null;
  readonly generated_at: string;
}

export interface NightWireMandateUpdateRequestView {
  readonly risk_band?: string;
  readonly horizon?: string;
  readonly coverage?: string;
  readonly expected_revision?: number;
  readonly idempotency_key?: string;
}

export interface NightWireDeskViewState {
  readonly status: NightWireDeskStatus;
  readonly session: NightWireWorkspaceSession | null;
  readonly snapshot: NightWireWorkspaceSnapshot | null;
  readonly revision: number | null;
  readonly currentBriefing: WireBriefingArtifact | null;
  readonly briefingVersions: readonly WireBriefingArtifact[];
  readonly currentMandate: MandateArtifactView | null;
  readonly currentBook: BookArtifactView | null;
  readonly currentLedger: LedgerArtifactView | null;
  readonly currentVerdict: WireVerdictArtifact | null;
  readonly isSubmitting: boolean;
  readonly isUpdatingMandate: boolean;
  readonly isRebriefing: boolean;
  readonly lastSubmissionResult: NightWireSubmissionResultView | null;
  readonly error: string | null;
  readonly submissionProblem: unknown;
  readonly mandateProblem: unknown;
  readonly refresh: () => Promise<NightWireWorkspaceSnapshot | null>;
  readonly submitPrompt: (
    request: NightWireSubmissionRequestView,
  ) => Promise<NightWireSubmissionResultView>;
  readonly updateMandate: (
    update: NightWireMandateUpdateRequestView,
  ) => Promise<MandateUpdateResultView>;
  readonly clearSubmissionProblem: () => void;
  readonly clearMandateProblem: () => void;
}

// Compile-time bidirectional contract parity checks against canonical API types.
type AssertAssignable<Source, Target> = Source extends Target ? true : never;
type DeepMutable<T> = { -readonly [K in keyof T]: DeepMutable<T[K]> };
export type NightWireDeskViewContractChecks = readonly [
  AssertAssignable<NightWireDeskState, NightWireDeskViewState>,
  AssertAssignable<ApiRoomSnapshot, NightWireWorkspaceSnapshot>,
  AssertAssignable<DeepMutable<NightWireWorkspaceSnapshot>, ApiRoomSnapshot>,
  AssertAssignable<ApiSession, NightWireWorkspaceSession>,
  AssertAssignable<NightWireWorkspaceSession, ApiSession>,
  AssertAssignable<ApiSubmissionRequest, NightWireSubmissionRequestView>,
  AssertAssignable<NightWireSubmissionRequestView, ApiSubmissionRequest>,
  AssertAssignable<ApiSubmissionResult, NightWireSubmissionResultView>,
  AssertAssignable<DeepMutable<NightWireSubmissionResultView>, ApiSubmissionResult>,
  AssertAssignable<ApiMandateUpdateRequest, NightWireMandateUpdateRequestView>,
  AssertAssignable<NightWireMandateUpdateRequestView, ApiMandateUpdateRequest>,
];

export interface NightWireWorkspaceProps {
  /** Room identifier mounted into the Night Wire desk. */
  readonly roomId: string | null;
  /** Optional authenticated principal scope. */
  readonly principalId?: string | null;
  /** Editorial product wordmark displayed in the Masthead. */
  readonly productName?: string;
  /** Optional API base URL forwarded to `useNightWireDesk`. */
  readonly baseUrl?: string;
  /** Optional pre-loaded RoomSnapshot for instant first render. */
  readonly initialSnapshot?: NightWireWorkspaceSnapshot | null;
  /** Optional pre-loaded Session for the masthead/session footer. */
  readonly initialSession?: NightWireWorkspaceSession | null;
  /** Whether `useNightWireDesk` should fetch `/api/v1/session` when `initialSession` is absent (defaults to `true`). */
  readonly loadSession?: boolean;
  /** Optional polling fallback interval in milliseconds. */
  readonly pollingIntervalMs?: number;
  /** Optional SSE reconnect backoff delays in milliseconds. */
  readonly reconnectDelaysMs?: readonly number[];
  /** Optional shell font/CSS asset status for degraded-asset notice display. */
  readonly assetState?: ShellAssetState;
  /** Optional visible masthead `PRIVACY [N]` trigger wired to the room-scoped privacy drawer. */
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  /** Optional multi-room list enabling dual-mode `DESK` / `ROOMS` rail switching. */
  readonly rooms?: readonly DeskRailRoomSummary[];
  /** Callback to switch active room from the `ROOMS` tab. */
  readonly onSelectRoom?: (roomId: string) => void;
  /** Callback to open the `+ NEW` room creation dialog. */
  readonly onOpenCreateRoom?: () => void;
  /** Optional runtime bot summaries for right-rail `BOT SPEC` capability inspection. */
  readonly bots?: readonly BadgeBotSummary[];
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshRuntimeState?: () => Promise<unknown> | void;
  /** Optional callback reporting live active room ID, title, revision, and principal ID. */
  readonly onActiveRoomChange?: (context: NightWireActiveRoomContext) => void;
  /** Optional auth-loss handler forwarded to `useNightWireDesk`. */
  readonly onAuthorizationLost?: (reason: NightWireAuthorizationLossReason) => void;
  /** Optional external panel-isolated error descriptors for right-rail panels. */
  readonly panelErrors?: NightWirePanelErrors;
  /** Optional external panel-retrying flags. */
  readonly retryingPanels?: NightWireRetryingPanels;
  /** Optional external thread failure Problem (e.g. for deterministic state display). */
  readonly threadError?: WireProblem | null;
  /** Optional panel-scoped retry handler; defaults to refreshing the authoritative snapshot. */
  readonly onRetryPanel?: (panel: NightWireIsolatedPanelKey) => void | Promise<void>;
}

export interface NightWireWorkspaceViewProps {
  readonly productName: string;
  readonly desk: NightWireDeskViewState;
  readonly assetState?: ShellAssetState;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly rooms?: readonly DeskRailRoomSummary[];
  readonly onSelectRoom?: (roomId: string) => void;
  readonly onOpenCreateRoom?: () => void;
  readonly bots?: readonly BadgeBotSummary[];
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshRuntimeState?: () => Promise<unknown> | void;
  readonly onActiveRoomChange?: (context: NightWireActiveRoomContext) => void;
  readonly panelErrors?: NightWirePanelErrors;
  readonly retryingPanels?: NightWireRetryingPanels;
  readonly threadError?: WireProblem | null;
  readonly onRetryPanel?: (panel: NightWireIsolatedPanelKey) => void | Promise<void>;
}

export interface NightWireWorkspacePresentationProps {
  readonly productName: string;
  readonly desk: NightWireDeskViewState;
  readonly assetState?: ShellAssetState;
  readonly privacyTrigger?: MastheadPrivacyTriggerProps;
  readonly rooms?: readonly DeskRailRoomSummary[];
  readonly onSelectRoom?: (roomId: string) => void;
  readonly onOpenCreateRoom?: () => void;
  readonly bots?: readonly BadgeBotSummary[];
  readonly activeRuns?: readonly BadgeRuntimeBotRun[];
  readonly busyRunIds?: ReadonlySet<string>;
  readonly cancelConflictByRunId?: Readonly<Record<string, BadgeCancelConflictNotice>>;
  readonly onCancelRun?: (runId: string, expectedRevision?: number) => Promise<unknown> | void;
  readonly onRefreshRuntimeState?: () => Promise<unknown> | void;
  readonly mobilePanel: DeskPanel;
  readonly onChangePanel: (panel: DeskPanel) => void;
  readonly sideTabsId: string;
  readonly sideTab: "brief" | "bot_spec";
  readonly inspectedBotPrincipalId: string | null;
  readonly onSelectSideTab: (tab: "brief" | "bot_spec") => void;
  readonly onSideTabButtonRef?: (tab: "brief" | "bot_spec", element: HTMLButtonElement | null) => void;
  readonly onFocusSideTab?: (tab: "brief" | "bot_spec") => void;
  readonly onInspectBotSpec: (principalId: string) => void;
  readonly externalPanelErrors?: NightWirePanelErrors;
  readonly externalRetryingPanels?: NightWireRetryingPanels;
  readonly externalThreadError: WireProblem | null;
  readonly selectedAgentId: string | null;
  readonly selectedBriefingId: string | null;
  readonly expandedThreadsByTurnId: Readonly<Record<string, boolean>>;
  readonly showNewReplyPill: boolean;
  readonly askDraft: string;
  readonly pendingQuestion: string | null;
  readonly pendingMandateLabel: string | null;
  readonly dismissedUnsupportedId: string | null;
  readonly dismissedThreadError: boolean;
  readonly dismissedAssetKey: string | null;
  readonly localPanelErrors: NightWirePanelErrors;
  readonly localRetryingPanels: NightWireRetryingPanels;
  readonly retryingRoom: boolean;
  readonly retryingSubmission: boolean;
  readonly announcement: string;
  readonly onMainElement: (element: HTMLElement | null) => void;
  readonly onWireScrollElement: (element: HTMLElement | null) => void;
  readonly onLedeCardElement: (element: HTMLElement | null) => void;
  readonly onAskInputElement: (element: HTMLInputElement | null) => void;
  readonly onWireScroll: () => void;
  readonly onToggleThreadExpand: (turnId: string) => void;
  readonly onJumpToPinned: () => void;
  readonly onJumpToLatestReply: () => void;
  readonly onSkipToWire: () => void;
  readonly onDismissAssetNotice: (signature: string) => void;
  readonly onSelectAgent: (principalId: string | null) => void;
  readonly onClearFilter: () => void;
  readonly onSelectBriefing: (artifactId: string) => void;
  readonly onPrefillDraft: (prompt: string) => void;
  readonly onAskDraftChange: (nextValue: string) => void;
  readonly onAskSubmit: (payload: AskZoneSubmitPayload) => Promise<boolean>;
  readonly onRetryFailedSubmission: () => void;
  readonly onDismissThreadError: () => void;
  readonly onUpdateMandate: (patch: MandateUpdatePatch) => Promise<MandateUpdateResultView>;
  readonly onRetryRoom: () => void;
  readonly onRetryPanel: (panel: NightWireIsolatedPanelKey) => void;
}

interface PendingSubmissionRetry {
  readonly request: NightWireSubmissionRequestView;
  readonly reuseIdempotencyKey: boolean;
}

const PANEL_LABELS: Readonly<Record<NightWireIsolatedPanelKey, string>> = {
  mandate: "Mandate",
  book: "The book",
  ledger: "Ledger",
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isFieldError(value: unknown): value is WireProblemFieldError {
  return (
    isRecord(value) &&
    typeof value.field === "string" &&
    typeof value.code === "string" &&
    typeof value.message === "string"
  );
}

function isWireProblemLike(value: unknown): value is WireProblem {
  if (!isRecord(value)) {
    return false;
  }
  if (
    typeof value.title !== "string" ||
    typeof value.detail !== "string" ||
    typeof value.code !== "string" ||
    typeof value.status !== "number" ||
    !Number.isFinite(value.status)
  ) {
    return false;
  }
  if (
    value.errors !== undefined &&
    (!Array.isArray(value.errors) || !value.errors.every(isFieldError))
  ) {
    return false;
  }
  return true;
}

function extractWireProblem(
  err: unknown,
  fallbackTitle: string,
  fallbackCode: string,
  fallbackDetail: string,
): WireProblem | null {
  if (err === null || err === undefined) {
    return null;
  }
  if (isRecord(err) && isWireProblemLike(err.problem)) {
    return err.problem;
  }
  if (isWireProblemLike(err)) {
    return err;
  }
  const status =
    isRecord(err) && typeof err.status === "number" && Number.isFinite(err.status)
      ? err.status
      : 0;
  return {
    type: "about:blank",
    title: fallbackTitle,
    status,
    detail: fallbackDetail,
    code: fallbackCode,
    instance: "",
  };
}

function isInlineValidationProblem(problem: WireProblem | null): boolean {
  if (!problem) {
    return false;
  }
  return (
    problem.status === 400 ||
    problem.status === 422 ||
    problem.code === "validation_error" ||
    problem.code === "validation_failed"
  );
}

function formatSessionHandle(
  session: NightWireWorkspaceSession | null,
  roomId: string | null,
): string {
  if (session?.session_id?.trim()) {
    return session.session_id.trim();
  }
  if (roomId?.trim()) {
    return roomId.trim();
  }
  return "";
}

function resolveMandateBandLabel(
  mandate: MandateArtifactView | null,
  riskBandValue?: string | null,
): string | null {
  const target = riskBandValue?.trim() || mandate?.risk_band?.trim() || "";
  if (!target) {
    return null;
  }
  const matched = mandate?.options?.risk_bands.find((option) => option.value === target);
  return matched ? matched.label : target;
}

function selectDispatchesForBriefing(
  contributions: readonly WireContribution[],
  activeBriefing: WireBriefingArtifact | null,
  hasBriefingHistory: boolean,
): readonly WireContribution[] {
  const sorted = [...contributions].sort((left, right) => left.order - right.order);
  const dispatches = sorted.filter((contribution) => contribution.kind === "dispatch");

  if (!activeBriefing) {
    return dispatches.filter((contribution) => contribution.status !== "superseded");
  }

  if (activeBriefing.contribution_ids.length > 0) {
    const linkedIds = new Set(activeBriefing.contribution_ids);
    const linkedDispatches = dispatches.filter((contribution) =>
      linkedIds.has(contribution.contribution_id),
    );
    if (linkedDispatches.length > 0 || activeBriefing.status === "superseded") {
      return linkedDispatches;
    }
  }

  if (hasBriefingHistory && activeBriefing.status === "current") {
    return dispatches.filter((contribution) => contribution.status !== "superseded");
  }

  return dispatches;
}

function findLatestReaderQuestion(
  contributions: readonly WireContribution[],
): WireContribution | null {
  const messages = contributions
    .filter((contribution) => contribution.kind === "message")
    .sort((left, right) => right.order - left.order);
  return messages[0] ?? null;
}

function resolveActiveUnsupportedId(
  lastSubmissionResult: NightWireSubmissionResultView | null,
  snapshot: NightWireWorkspaceSnapshot | null,
): string | null {
  if (lastSubmissionResult?.status === "unsupported") {
    return lastSubmissionResult.submission_id;
  }
  if (snapshot?.filing?.status === "unsupported") {
    return snapshot.filing.submission_id;
  }
  return null;
}

function buildIdempotencyKey(prefix: string, seq: number): string {
  return `nw-${prefix}-${Date.now()}-${seq}`;
}

function buildSubmissionRequest(
  payload: AskZoneSubmitPayload,
  idempotencyKey: string,
  expectedRevision: number | null,
): NightWireSubmissionRequestView {
  const request = {} as {
    prompt: string;
    idempotency_key: string;
    expected_revision?: number;
    starter_id?: string | null;
    addressed_principal_ids?: string[];
  };
  request.prompt = payload.prompt;
  request.idempotency_key = idempotencyKey;
  if (expectedRevision !== null) {
    request.expected_revision = expectedRevision;
  }
  if (payload.starter_id !== null) {
    request.starter_id = payload.starter_id;
  }
  if (payload.addressed_principal_ids.length > 0) {
    request.addressed_principal_ids = [...payload.addressed_principal_ids];
  }
  return request;
}

function buildRefreshedSubmissionRequest(
  prior: NightWireSubmissionRequestView,
  idempotencyKey: string,
  expectedRevision: number | null,
): NightWireSubmissionRequestView {
  const request = {} as {
    prompt: string;
    idempotency_key: string;
    expected_revision?: number;
    starter_id?: string | null;
    addressed_principal_ids?: string[];
  };
  request.prompt = prior.prompt;
  request.idempotency_key = idempotencyKey;
  if (expectedRevision !== null) {
    request.expected_revision = expectedRevision;
  }
  if (prior.starter_id !== undefined && prior.starter_id !== null) {
    request.starter_id = prior.starter_id;
  }
  if (prior.addressed_principal_ids && prior.addressed_principal_ids.length > 0) {
    request.addressed_principal_ids = [...prior.addressed_principal_ids];
  }
  return request;
}

function buildMandateUpdateRequest(
  patch: MandateUpdatePatch,
  idempotencyKey: string,
  expectedRevision: number | null,
): NightWireMandateUpdateRequestView {
  const request = {} as {
    risk_band?: string;
    horizon?: string;
    coverage?: string;
    expected_revision?: number;
    idempotency_key?: string;
  };
  if (patch.risk_band !== undefined) {
    request.risk_band = patch.risk_band;
  }
  if (patch.horizon !== undefined) {
    request.horizon = patch.horizon;
  }
  if (patch.coverage !== undefined) {
    request.coverage = patch.coverage;
  }
  if (expectedRevision !== null) {
    request.expected_revision = expectedRevision;
  }
  request.idempotency_key = idempotencyKey;
  return request;
}

function hasActiveFiling(snapshot: NightWireWorkspaceSnapshot | null): boolean {
  if (!snapshot) {
    return false;
  }
  const filingInProgress = Boolean(
    snapshot.filing &&
      snapshot.filing.status === "filed" &&
      (snapshot.filing.completed_at === null ||
        snapshot.filing.steps.some(
          (step) => step.status === "active" || step.status === "pending",
        )),
  );
  const dispatchFiling = snapshot.contributions.some(
    (contribution) => contribution.kind === "dispatch" && contribution.status === "filing",
  );
  return filingInProgress || dispatchFiling;
}

export function NightWireWorkspacePresentation({
  productName,
  desk,
  assetState,
  privacyTrigger,
  rooms,
  onSelectRoom,
  onOpenCreateRoom,
  bots,
  activeRuns = [],
  busyRunIds,
  cancelConflictByRunId,
  onCancelRun,
  onRefreshRuntimeState,
  mobilePanel,
  onChangePanel,
  sideTabsId,
  sideTab,
  inspectedBotPrincipalId,
  onSelectSideTab,
  onSideTabButtonRef,
  onFocusSideTab,
  onInspectBotSpec,
  externalPanelErrors,
  externalRetryingPanels,
  externalThreadError,
  selectedAgentId,
  selectedBriefingId,
  expandedThreadsByTurnId,
  showNewReplyPill,
  askDraft,
  pendingQuestion,
  pendingMandateLabel,
  dismissedUnsupportedId,
  dismissedThreadError,
  dismissedAssetKey,
  localPanelErrors,
  localRetryingPanels,
  retryingRoom,
  retryingSubmission,
  announcement,
  onMainElement,
  onWireScrollElement,
  onLedeCardElement,
  onAskInputElement,
  onWireScroll,
  onToggleThreadExpand,
  onJumpToPinned,
  onJumpToLatestReply,
  onSkipToWire,
  onDismissAssetNotice,
  onSelectAgent,
  onClearFilter,
  onSelectBriefing,
  onPrefillDraft,
  onAskDraftChange,
  onAskSubmit,
  onRetryFailedSubmission,
  onDismissThreadError,
  onUpdateMandate,
  onRetryRoom,
  onRetryPanel,
}: NightWireWorkspacePresentationProps) {
  const snapshot = desk.snapshot;
  const roomId = snapshot?.room.room_id ?? null;
  const currentBriefing = desk.currentBriefing;
  const briefingVersions = desk.briefingVersions;
  const allVerdicts: readonly WireVerdictArtifact[] = snapshot
    ? snapshot.artifacts.filter(
        (artifact): artifact is WireVerdictArtifact => artifact.kind === "verdict",
      )
    : [];

  const activeBriefing =
    (selectedBriefingId
      ? briefingVersions.find((item) => item.artifact_id === selectedBriefingId)
      : null) ??
    currentBriefing ??
    briefingVersions[0] ??
    null;

  const isViewingArchivedBriefing = Boolean(
    activeBriefing &&
      currentBriefing &&
      activeBriefing.artifact_id !== currentBriefing.artifact_id &&
      activeBriefing.status === "superseded",
  );

  const activeVerdict = matchVerdictForBriefing(activeBriefing, allVerdicts, desk.currentVerdict);

  const participants = snapshot?.participants ?? [];
  const chief = participants.find(
    (participant) =>
      participant.kind === "bot" &&
      (participant.callsign?.toUpperCase() === "ATLAS" ||
        participant.handle?.toLowerCase() === "@atlas"),
  );
  const chiefName = chief?.display_name ?? "Atlas";
  const chiefRole = chief?.specialty ?? "desk chief";

  const selectedAgent = selectedAgentId
    ? participants.find(
        (participant) =>
          participant.principal_id === selectedAgentId &&
          participant.kind === "bot" &&
          participant.status !== "removed",
      ) ?? null
    : null;
  const effectiveSelectedAgentId = selectedAgent ? selectedAgent.principal_id : null;
  const activeFilterLabel = selectedAgent
    ? (selectedAgent.callsign?.trim() || selectedAgent.display_name).toUpperCase()
    : null;

  const submissionWireProblem = extractWireProblem(
    desk.submissionProblem,
    "Filing failed",
    "submission_failed",
    "The desk could not file this question.",
  );
  const askInlineError = isInlineValidationProblem(submissionWireProblem)
    ? submissionWireProblem
    : null;
  const resolvedThreadError =
    externalThreadError ??
    (!dismissedThreadError && submissionWireProblem && !askInlineError
      ? submissionWireProblem
      : null);

  const mandateWireProblem = extractWireProblem(
    desk.mandateProblem,
    "Mandate update failed",
    "mandate_update_failed",
    "The mandate update could not be applied.",
  );

  const activeUnsupportedId = resolveActiveUnsupportedId(desk.lastSubmissionResult, snapshot);
  const unsupportedSuppressed =
    activeUnsupportedId !== null && activeUnsupportedId === dismissedUnsupportedId;

  const isUnsupportedScope = Boolean(
    !desk.isSubmitting &&
      !desk.isRebriefing &&
      !resolvedThreadError &&
      activeUnsupportedId !== null &&
      !unsupportedSuppressed,
  );

  const scopeExplanationText =
    (desk.lastSubmissionResult?.status === "unsupported"
      ? desk.lastSubmissionResult.scope_explanation
      : null) ??
    snapshot?.filing?.scope_explanation ??
    "This synthetic desk files full dispatches for its authored demo scenarios.";

  const scopeFiledAt =
    (desk.lastSubmissionResult?.status === "unsupported"
      ? (desk.lastSubmissionResult.filing.completed_at ??
        desk.lastSubmissionResult.filing.started_at)
      : null) ??
    snapshot?.filing?.completed_at ??
    snapshot?.filing?.started_at ??
    null;

  const isRebriefing = desk.isRebriefing;
  const isConvening = Boolean(
    !isRebriefing && (desk.isSubmitting || hasActiveFiling(snapshot)),
  );

  const activeThreadSummary: WireCollapsedThreadSummary | null =
    !isViewingArchivedBriefing && snapshot?.thread_summaries && snapshot.thread_summaries.length > 0
      ? activeBriefing
        ? (snapshot.thread_summaries.find(
            (summary) => summary.briefing_artifact_id === activeBriefing.artifact_id,
          ) ?? null)
        : snapshot.thread_summaries.length === 1
          ? snapshot.thread_summaries[0]!
          : null
      : null;

  const activeThreadExpanded = activeThreadSummary
    ? Object.hasOwn(expandedThreadsByTurnId, activeThreadSummary.turn_id)
      ? Boolean(expandedThreadsByTurnId[activeThreadSummary.turn_id])
      : !activeThreadSummary.default_collapsed
    : undefined;

  const primaryPin =
    snapshot?.pins && snapshot.pins.length > 0
      ? (snapshot.pins.find((pin) => pin.scope === "room") ?? snapshot.pins[0]!)
      : null;
  const pinnedLabel = primaryPin
    ? primaryPin.summary_pill?.trim() ||
      (primaryPin.label?.trim() ? `PINNED · ${primaryPin.label.trim()}` : "PINNED")
    : null;

  const isFirstPaintLoading = desk.status === "loading" && snapshot === null;
  const isRoomUnavailable =
    snapshot === null &&
    (desk.status === "unauthorized" || desk.status === "unavailable" || desk.status === "error");

  const dispatchesForView = snapshot
    ? selectDispatchesForBriefing(
        snapshot.contributions,
        activeBriefing,
        briefingVersions.length > 1,
      )
    : [];

  const isIdleDesk = Boolean(
    !isFirstPaintLoading &&
      !isRoomUnavailable &&
      !isConvening &&
      !isRebriefing &&
      !isUnsupportedScope &&
      !resolvedThreadError &&
      (desk.status === "idle" || (activeBriefing === null && dispatchesForView.length === 0)),
  );

  const workspaceStateAttr = isFirstPaintLoading
    ? "loading"
    : isRoomUnavailable
      ? desk.status
      : resolvedThreadError
        ? "failed"
        : isUnsupportedScope
          ? "scope-sheet"
          : isRebriefing
            ? "rebriefing"
            : isConvening
              ? "convening"
              : isIdleDesk
                ? "idle"
                : "ready";

  const latestMessage = snapshot ? findLatestReaderQuestion(snapshot.contributions) : null;
  const displayedQuestion =
    pendingQuestion ?? latestMessage?.body ?? latestMessage?.title ?? null;

  const activeStarterId =
    isUnsupportedScope || isIdleDesk || pendingQuestion !== null
      ? null
      : (snapshot?.filing?.starter_id ?? null);

  const rebriefedMandateLabel = isRebriefing
    ? (pendingMandateLabel ?? resolveMandateBandLabel(desk.currentMandate))
    : briefingVersions.length > 1 && !isViewingArchivedBriefing
      ? resolveMandateBandLabel(desk.currentMandate)
      : null;

  const questionStatus: "idle" | "convening" | "ready" | "rebriefing" | "unsupported" | "failed" =
    resolvedThreadError
      ? "failed"
      : isUnsupportedScope
        ? "unsupported"
        : isRebriefing
          ? "rebriefing"
          : isConvening
            ? "convening"
            : isIdleDesk
              ? "idle"
              : "ready";

  const effectivePanelErrors: NightWirePanelErrors = {
    mandate: externalPanelErrors?.mandate ?? localPanelErrors.mandate,
    book: externalPanelErrors?.book ?? localPanelErrors.book,
    ledger: externalPanelErrors?.ledger ?? localPanelErrors.ledger,
  };

  const effectiveRetryingPanels: NightWireRetryingPanels = {
    mandate: Boolean(externalRetryingPanels?.mandate || localRetryingPanels.mandate),
    book: Boolean(externalRetryingPanels?.book || localRetryingPanels.book),
    ledger: Boolean(externalRetryingPanels?.ledger || localRetryingPanels.ledger),
  };

  const sessionHandle = formatSessionHandle(desk.session, roomId);
  const openedAt = snapshot?.room.created_at ?? "";
  const mode = snapshot?.mode ?? "synthetic";
  const filedCount = snapshot?.counts.dispatches ?? dispatchesForView.length;
  const agentCount = snapshot?.counts.bot_participants;

  const assetFailures = assetState?.status === "degraded" ? assetState.failures : [];
  const assetSignature = assetFailures.map((failure) => `${failure.kind}:${failure.name}`).join("|");
  const showAssetNotice = assetFailures.length > 0 && dismissedAssetKey !== assetSignature;

  const hasSideInspectorTabs = bots !== undefined || rooms !== undefined;
  const effectiveSideTab: "brief" | "bot_spec" = hasSideInspectorTabs ? sideTab : "brief";
  const handleSideTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    let nextTab: "brief" | "bot_spec" | null = null;
    if (
      event.key === "ArrowRight" ||
      event.key === "ArrowLeft" ||
      event.key === "ArrowDown" ||
      event.key === "ArrowUp"
    ) {
      nextTab = effectiveSideTab === "brief" ? "bot_spec" : "brief";
    } else if (event.key === "Home") {
      nextTab = "brief";
    } else if (event.key === "End") {
      nextTab = "bot_spec";
    }
    if (nextTab !== null) {
      event.preventDefault();
      onSelectSideTab(nextTab);
      if (onFocusSideTab) {
        onFocusSideTab(nextTab);
      } else {
        const targetId = `${sideTabsId}-tab-${nextTab}`;
        event.currentTarget.parentElement
          ?.querySelector<HTMLButtonElement>(`button[id="${targetId}"]`)
          ?.focus();
      }
    }
  };

  return (
    <div
      className="nightwire-app"
      data-theme="night-wire"
      data-mobile-panel={mobilePanel}
      onKeyDown={(event) => {
        if (event.key === "Escape" && mobilePanel !== "wire" && !event.defaultPrevented && !privacyTrigger?.open) {
          event.preventDefault();
          onChangePanel("wire");
        }
      }}
    >
      <a className="nightwire-skip-link" href="#night-wire-main" onClick={() => mobilePanel !== "wire" ? onChangePanel("wire") : onSkipToWire()}>
        Skip to the wire
      </a>

      <Masthead
        productName={productName}
        mode={mode}
        privacyTrigger={privacyTrigger}
        panel={mobilePanel}
        onChangePanel={onChangePanel}
      >
          <WireTopBar
            roomName={snapshot?.room.title || rooms?.find((room) => room.room_id === roomId)?.title || "Night Wire"}
            pinnedVersion={briefingVersions.find((item) => item.artifact_id === primaryPin?.target_id)?.version}
            activeFilterLabel={activeFilterLabel}
            pinnedLabel={
              activeBriefing && !resolvedThreadError && !isIdleDesk && !isUnsupportedScope
                ? pinnedLabel
                : null
            }
            onJumpToPinned={onJumpToPinned}
          />
      </Masthead>

      {showAssetNotice ? (
        <section
          className="nightwire-problem-inline"
          role="status"
          aria-label="Shell asset notice"
          data-asset-status="degraded"
        >
          <span className="nightwire-problem-title">Some styles couldn’t load</span>
          <span className="nightwire-problem-detail">
            Using substitutes for {assetFailures.map((failure) => failure.name).join(", ")}.
          </span>{" "}
          <button
            type="button"
            className="nightwire-side-retry"
            onClick={() => onDismissAssetNotice(assetSignature)}
          >
            Dismiss
          </button>
        </section>
      ) : null}

      {/* Keep updates outside busy or hidden panels. Orca treats role="status" as a status bar. */}
      <div
        className="nightwire-sr-only"
        aria-live="polite"
        aria-atomic="true"
        data-nightwire-live-region="workspace"
      >
        {announcement}
      </div>

      <div className="nightwire-grid">
        <DeskRail
          participants={participants}
          filedCount={filedCount}
          agentCount={agentCount}
          selectedAgentId={effectiveSelectedAgentId}
          onSelectAgent={onSelectAgent}
          sessionId={sessionHandle}
          openedAt={openedAt}
          isConvening={isConvening || isRebriefing}
          loading={isFirstPaintLoading}
          rooms={rooms}
          activeRoomId={roomId}
          onSelectRoom={onSelectRoom && ((selectedRoomId) => {
            if (effectiveSelectedAgentId) onClearFilter();
            if (mobilePanel === "desk") onChangePanel("wire");
            onSelectRoom(selectedRoomId);
          })}
          onOpenCreateRoom={onOpenCreateRoom}
          onInspectBotSpec={hasSideInspectorTabs ? onInspectBotSpec : undefined}
          inspectedBotPrincipalId={inspectedBotPrincipalId}
        />

        <main
          ref={onMainElement}
          id="night-wire-main"
          tabIndex={-1}
          className="nightwire-wire"
          aria-label="The wire"
          aria-busy={isFirstPaintLoading || isConvening || isRebriefing || undefined}
          data-workspace-state={workspaceStateAttr}
          data-room-id={roomId ?? undefined}
        >
          <div
            ref={onWireScrollElement}
            className="nightwire-wire-scroll"
            tabIndex={isUnsupportedScope ? 0 : undefined}
            onScroll={onWireScroll}
          >
            {isFirstPaintLoading ? (
              <FirstPaintSkeleton />
            ) : isRoomUnavailable ? (
              <WorkspaceUnavailableState
                kind={
                  desk.status === "unauthorized" || desk.status === "unavailable"
                    ? desk.status
                    : "error"
                }
                detail={desk.error}
                onRetry={desk.status !== "unauthorized" ? onRetryRoom : undefined}
                retrying={retryingRoom}
              />
            ) : (
              <>
                {displayedQuestion && !isIdleDesk ? (
                  <QuestionBlock
                    question={displayedQuestion}
                    author={pendingQuestion || (latestMessage && latestMessage.author.principal_id === desk.session?.principal.principal_id)
                      ? "You" : latestMessage?.author.display_name}
                    filedAt={
                      isUnsupportedScope
                        ? scopeFiledAt
                        : (latestMessage?.created_at ?? activeBriefing?.created_at ?? null)
                    }
                    agentCount={agentCount}
                    convenedMs={snapshot?.filing?.convened_ms ?? null}
                    status={questionStatus}
                    rebriefedMandateLabel={rebriefedMandateLabel}
                  />
                ) : null}

                {isRebriefing ? (
                  <RebriefingNotice mandateLabel={rebriefedMandateLabel} />
                ) : null}

                {resolvedThreadError ? (
                  <ThreadErrorCard
                    problem={resolvedThreadError}
                    onRetry={onRetryFailedSubmission}
                    onDismiss={snapshot ? onDismissThreadError : undefined}
                    retrying={desk.isSubmitting || retryingSubmission}
                  />
                ) : isUnsupportedScope ? (
                  <ScopeSheetCard
                    scopeExplanation={scopeExplanationText}
                    hasStarters={Boolean(snapshot?.starters?.length)}
                  />
                ) : isConvening && !activeBriefing ? (
                  <ConveningState
                    chiefName={chiefName}
                    chiefRole={chiefRole}
                    steps={snapshot?.filing?.steps ?? []}
                  />
                ) : isIdleDesk ? (
                  <IdleDeskState
                    onDraftExample={snapshot?.synthetic && !snapshot.starters?.length && !askDraft
                      ? onPrefillDraft : undefined}
                  />
                ) : (
                  <>
                    <BriefingHistoryBar
                      key={roomId ?? "no-room"}
                      briefings={briefingVersions}
                      selectedBriefingId={activeBriefing?.artifact_id ?? null}
                      onSelectBriefing={onSelectBriefing}
                      verdicts={allVerdicts}
                      contributions={snapshot?.contributions ?? []}
                      evidence={snapshot?.evidence ?? []}
                      rebriefComparisons={snapshot?.rebrief_comparisons ?? []}
                    />

                    <LedeCard
                      briefing={activeBriefing}
                      briefings={activeBriefing ? [activeBriefing] : []}
                      verdict={activeVerdict}
                      verdicts={allVerdicts}
                      evidence={snapshot?.evidence ?? []}
                      participants={participants}
                      selectedBriefingId={activeBriefing?.artifact_id ?? null}
                      isConvening={isConvening}
                      isRebriefing={isRebriefing}
                      cardRef={onLedeCardElement}
                    />
                  </>
                )}

                {!isIdleDesk && !isUnsupportedScope ? (
                  <DispatchStack
                    dispatches={dispatchesForView}
                    participants={participants}
                    evidence={snapshot?.evidence ?? []}
                    counts={
                      isViewingArchivedBriefing || !snapshot ? null : snapshot.counts
                    }
                    filterAgent={effectiveSelectedAgentId}
                    isConvening={isConvening}
                    staggerMode={isConvening ? "convene" : "quiet"}
                    threadSummary={activeThreadSummary}
                    threadExpanded={activeThreadExpanded}
                    onToggleThreadExpand={onToggleThreadExpand}
                  />
                ) : null}

                {showNewReplyPill ? (
                  <button
                    type="button"
                    className="nightwire-new-reply-pill"
                    data-testid="nightwire-new-reply-pill"
                    onClick={onJumpToLatestReply}
                  >
                    ↓ New reply
                  </button>
                ) : null}
              </>
            )}
          </div>

          <AskZone
            roomId={roomId}
            starters={snapshot?.starters ?? []}
            activeStarterId={activeStarterId}
            participants={participants}
            mode={mode}
            value={askDraft}
            onValueChange={onAskDraftChange}
            onInputElement={onAskInputElement}
            onSubmit={onAskSubmit}
            hasActiveFilter={effectiveSelectedAgentId !== null}
            activeFilterLabel={activeFilterLabel}
            activeDisplayFilterPrincipalIds={
              effectiveSelectedAgentId ? [effectiveSelectedAgentId] : []
            }
            onClearFilter={onClearFilter}
            isSubmitting={desk.isSubmitting || retryingSubmission}
            disabled={isFirstPaintLoading || isRoomUnavailable || snapshot === null}
            error={askInlineError}
          />
        </main>

        <aside
          className="nightwire-side"
          aria-label="Mandate, portfolio and sources"
          tabIndex={-1}
          aria-busy={isFirstPaintLoading || undefined}
        >
          {hasSideInspectorTabs ? (
            <div className="nightwire-side-tabs" role="tablist" aria-label="Right inspector mode">
              <button
                id={`${sideTabsId}-tab-brief`}
                ref={(node) => onSideTabButtonRef?.("brief", node)}
                type="button"
                role="tab"
                className="nightwire-side-tab"
                aria-selected={effectiveSideTab === "brief"}
                aria-controls={`${sideTabsId}-panel-brief`}
                tabIndex={effectiveSideTab === "brief" ? 0 : -1}
                onClick={() => onSelectSideTab("brief")}
                onKeyDown={handleSideTabKeyDown}
              >
                <OverviewIcon /> Brief
              </button>
              <button
                id={`${sideTabsId}-tab-bot_spec`}
                ref={(node) => onSideTabButtonRef?.("bot_spec", node)}
                type="button"
                role="tab"
                className="nightwire-side-tab"
                aria-selected={effectiveSideTab === "bot_spec"}
                aria-controls={`${sideTabsId}-panel-bot_spec`}
                tabIndex={effectiveSideTab === "bot_spec" ? 0 : -1}
                onClick={() => onSelectSideTab("bot_spec")}
                onKeyDown={handleSideTabKeyDown}
              >
                <BotIcon size={16} /> Bot details
              </button>
            </div>
          ) : null}

          <div
            id={hasSideInspectorTabs ? `${sideTabsId}-panel-brief` : undefined}
            role={hasSideInspectorTabs ? "tabpanel" : undefined}
            aria-labelledby={hasSideInspectorTabs ? `${sideTabsId}-tab-brief` : undefined}
            hidden={hasSideInspectorTabs && effectiveSideTab !== "brief"}
          >
            {(!hasSideInspectorTabs || effectiveSideTab === "brief") ? (
              <>
                {effectivePanelErrors.mandate ? (
                  <PanelErrorCard
                    panelKey="mandate"
                    panelName="Mandate"
                    problem={effectivePanelErrors.mandate}
                    onRetry={() => onRetryPanel("mandate")}
                    retrying={Boolean(effectiveRetryingPanels.mandate)}
                  />
                ) : (
                  <MandatePanel
                    mandate={desk.currentMandate}
                    onUpdateMandate={snapshot ? onUpdateMandate : undefined}
                    isUpdating={desk.isUpdatingMandate}
                    disabled={isFirstPaintLoading || isRoomUnavailable || snapshot === null}
                    error={mandateWireProblem}
                    isLoading={isFirstPaintLoading}
                    onRetry={
                      !desk.currentMandate && !isFirstPaintLoading
                        ? () => onRetryPanel("mandate")
                        : undefined
                    }
                  />
                )}

                {effectivePanelErrors.book ? (
                  <PanelErrorCard
                    panelKey="book"
                    panelName="Portfolio"
                    problem={effectivePanelErrors.book}
                    onRetry={() => onRetryPanel("book")}
                    retrying={Boolean(effectiveRetryingPanels.book)}
                  />
                ) : (
                  <BookPanel
                    book={desk.currentBook}
                    onSelectSymbol={onPrefillDraft}
                    isLoading={isFirstPaintLoading}
                  />
                )}

                {effectivePanelErrors.ledger ? (
                  <PanelErrorCard
                    panelKey="ledger"
                    panelName="Sources"
                    problem={effectivePanelErrors.ledger}
                    onRetry={() => onRetryPanel("ledger")}
                    retrying={Boolean(effectiveRetryingPanels.ledger)}
                  />
                ) : (
                  <LedgerPanel
                    ledger={desk.currentLedger}
                    isPending={Boolean(isConvening && !desk.currentLedger)}
                    isLoading={isFirstPaintLoading}
                  />
                )}
              </>
            ) : null}
          </div>

          {hasSideInspectorTabs ? (
            <div
              id={`${sideTabsId}-panel-bot_spec`}
              role="tabpanel"
              aria-labelledby={`${sideTabsId}-tab-bot_spec`}
              hidden={effectiveSideTab !== "bot_spec"}
            >
              {effectiveSideTab === "bot_spec" ? (
                <section
                  className="nightwire-panel"
                  aria-label="Bot capability specification"
                  data-testid="nightwire-bot-spec-panel"
                >
                  {!inspectedBotPrincipalId && (
                    <div className="nightwire-panel-head">
                      <h2 className="nightwire-micro nightwire-panel-title">Desk bots</h2>
                      <span className="nightwire-micro">{bots?.length ?? 0}</span>
                    </div>
                  )}
                  {(() => {
                    const availableBots = bots ?? [];
                    const displayBots = inspectedBotPrincipalId
                      ? availableBots.filter(
                          (bot) =>
                            bot.principal_id === inspectedBotPrincipalId ||
                            bot.bot_id === inspectedBotPrincipalId,
                        )
                      : availableBots;

                    if (displayBots.length === 0) {
                      const matchedParticipant = inspectedBotPrincipalId
                        ? participants.find(
                            (participant) => participant.principal_id === inspectedBotPrincipalId,
                          ) ?? null
                        : null;
                      const name = matchedParticipant?.callsign?.trim() || matchedParticipant?.display_name;
                      return (
                        <div className="tq-bot-permissions">
                          {matchedParticipant && name && (
                            <header>
                              <BotAvatar principalId={matchedParticipant.principal_id} displayName={name} size={54} />
                              <div>
                                <h3>{name}</h3>
                                {matchedParticipant.specialty}
                              </div>
                            </header>
                          )}
                          <p>Bot settings and room permissions aren’t available for this selection.</p>
                        </div>
                      );
                    }

                    return (
                      <div style={{ display: "flex", flexDirection: "column", gap: "8px", minWidth: 0 }}>
                        {availableBots.map((bot) => (
                          <BotCapabilityBadge
                            key={bot.bot_id + "-" + (inspectedBotPrincipalId ?? "list")}
                            bot={bot}
                            activeRuns={activeRuns}
                            busyRunIds={busyRunIds}
                            cancelConflictByRunId={cancelConflictByRunId}
                            defaultExpanded={inspectedBotPrincipalId === bot.principal_id || inspectedBotPrincipalId === bot.bot_id}
                            onCancelRun={onCancelRun}
                            onRefreshState={onRefreshRuntimeState}
                          />
                        ))}
                      </div>
                    );
                  })()}
                </section>
              ) : null}
            </div>
          ) : null}
        </aside>
      </div>
    </div>
  );
}

export function NightWireWorkspaceView({
  productName,
  desk,
  assetState,
  privacyTrigger,
  rooms,
  onSelectRoom,
  onOpenCreateRoom,
  bots,
  activeRuns,
  busyRunIds,
  cancelConflictByRunId,
  onCancelRun,
  onRefreshRuntimeState,
  onActiveRoomChange,
  panelErrors,
  retryingPanels,
  threadError = null,
  onRetryPanel,
}: NightWireWorkspaceViewProps) {
  const roomId = desk.snapshot?.room.room_id ?? null;
  const snapshotRevision = desk.revision;
  const currentBriefingId = desk.currentBriefing?.artifact_id ?? null;
  const currentBriefingVersion = desk.currentBriefing?.version ?? null;
  const currentMandate = desk.currentMandate;
  const currentBook = desk.currentBook;
  const currentLedger = desk.currentLedger;
  const isSubmitting = desk.isSubmitting;
  const isRebriefing = desk.isRebriefing;
  const filingActive = hasActiveFiling(desk.snapshot);
  const activeUnsupportedId = resolveActiveUnsupportedId(desk.lastSubmissionResult, desk.snapshot);
  const submissionProblem = desk.submissionProblem;

  const mountedRef = useRef(true);
  const roomEpochRef = useRef(0);
  const mainRef = useRef<HTMLElement | null>(null);
  const wireScrollRef = useRef<HTMLElement | null>(null);
  const ledeCardRef = useRef<HTMLElement | null>(null);
  const isNearBottomRef = useRef(true);
  const showNewReplyPillRef = useRef(false);
  const previousContributionCountRef = useRef<number | null>(null);
  const askInputRef = useRef<HTMLInputElement | null>(null);
  const idempotencySeqRef = useRef(0);
  const latestRevisionRef = useRef<number | null>(snapshotRevision);
  const pendingRetrySubmissionRef = useRef<PendingSubmissionRetry | null>(null);
  const pendingConflictRefreshRef = useRef<Promise<NightWireWorkspaceSnapshot | null> | null>(
    null,
  );
  const retryingSubmissionRef = useRef(false);
  const submissionRetrySeqRef = useRef(0);
  const pendingQuestionTargetRevisionRef = useRef<number | null>(null);
  const roomRetrySeqRef = useRef(0);
  const panelRetrySeqRef = useRef<Record<NightWireIsolatedPanelKey, number>>({
    mandate: 0,
    book: 0,
    ledger: 0,
  });
  const announcementTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingAnnouncementRef = useRef(new Map<AnnouncementTopic, string>());
  const previousRoomIdRef = useRef<string | null>(roomId);
  const hasHydratedSnapshotRef = useRef(false);
  const previousCurrentBriefingIdRef = useRef<string | null>(null);
  const progressHandledRef = useRef(false);
  const previousMandateSummaryRef = useRef("");
  const previousUnsupportedIdRef = useRef<string | null>(null);
  const previousThreadFailedRef = useRef(false);
  const pendingMandateLabelRef = useRef<string | null>(null);
  const activeAgentFilterRef = useRef<string | null>(null);
  const dismissedUnsupportedIdRef = useRef<string | null>(null);

  const sideTabsId = useId();
  const sideTabRefs = useRef<Partial<Record<"brief" | "bot_spec", HTMLButtonElement | null>>>({});
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
  const [selectedBriefingId, setSelectedBriefingId] = useState<string | null>(null);
  const [expandedThreadsByTurnId, setExpandedThreadsByTurnId] = useState<
    Readonly<Record<string, boolean>>
  >({});
  const [showNewReplyPill, setShowNewReplyPill] = useState(false);
  const [mobilePanel, setMobilePanel] = useState<DeskPanel>("wire");
  const [sideTab, setSideTab] = useState<"brief" | "bot_spec">("brief");
  const [inspectedBotPrincipalId, setInspectedBotPrincipalId] = useState<string | null>(null);
  // Each edit owns a distinct draft, even if the reader types the same question again.
  const [askDraft, setAskDraft] = useState({ text: "" });
  const [pendingQuestion, setPendingQuestion] = useState<string | null>(null);
  const [pendingMandateLabel, setPendingMandateLabel] = useState<string | null>(null);
  const [dismissedUnsupportedId, setDismissedUnsupportedId] = useState<string | null>(null);
  const [dismissedThreadError, setDismissedThreadError] = useState(false);
  const [dismissedAssetKey, setDismissedAssetKey] = useState<string | null>(null);
  const [localPanelErrors, setLocalPanelErrors] = useState<NightWirePanelErrors>({});
  const [localRetryingPanels, setLocalRetryingPanels] = useState<NightWireRetryingPanels>({});
  const [retryingRoom, setRetryingRoom] = useState(false);
  const [retryingSubmission, setRetryingSubmission] = useState(false);
  const [announcement, setAnnouncement] = useState("");

  function clearPendingAnnouncements(): void {
    if (announcementTimerRef.current !== null) {
      clearTimeout(announcementTimerRef.current);
      announcementTimerRef.current = null;
    }
    pendingAnnouncementRef.current.clear();
  }

  function enqueueAnnouncement(message: string, topic: AnnouncementTopic, expectedEpoch?: number): void {
    if (!mountedRef.current) {
      return;
    }
    if (expectedEpoch !== undefined && roomEpochRef.current !== expectedEpoch) {
      return;
    }
    const trimmed = message.trim();
    if (!trimmed) {
      return;
    }
    const queue = pendingAnnouncementRef.current;
    // One update per topic in this batch. A result replaces progress but keeps other cues.
    const awaitingFlush = queue.size > 0;
    queue.set(topic, trimmed);
    if (awaitingFlush) return;
    // New information supersedes a delayed repeat from the previous batch.
    if (announcementTimerRef.current !== null) clearTimeout(announcementTimerRef.current);
    const scheduledEpoch = roomEpochRef.current;
    announcementTimerRef.current = setTimeout(() => {
      announcementTimerRef.current = null;
      if (!mountedRef.current || roomEpochRef.current !== scheduledEpoch) {
        queue.clear();
        return;
      }
      const next = [...queue.values()].join(" ");
      queue.clear();
      if (next !== announcement) {
        setAnnouncement(next);
        return;
      }
      // Chromium needs time to observe the clear before identical text is reinserted.
      setAnnouncement("");
      announcementTimerRef.current = setTimeout(() => {
        announcementTimerRef.current = null;
        setAnnouncement(next);
      }, 150);
    }, 0);
  }

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      roomEpochRef.current += 1;
      clearPendingAnnouncements();
    };
  }, []);

  // Reset room-scoped presentation state, pending timers, and in-flight epoch on room navigation.
  useEffect(() => {
    if (previousRoomIdRef.current === roomId) {
      return;
    }
    previousRoomIdRef.current = roomId;
    roomEpochRef.current += 1;
    roomRetrySeqRef.current += 1;
    panelRetrySeqRef.current.mandate += 1;
    panelRetrySeqRef.current.book += 1;
    panelRetrySeqRef.current.ledger += 1;
    clearPendingAnnouncements();
    hasHydratedSnapshotRef.current = false;
    previousCurrentBriefingIdRef.current = null;
    progressHandledRef.current = false;
    previousMandateSummaryRef.current = "";
    previousUnsupportedIdRef.current = null;
    previousThreadFailedRef.current = false;
    pendingMandateLabelRef.current = null;
    activeAgentFilterRef.current = null;
    dismissedUnsupportedIdRef.current = null;
    pendingRetrySubmissionRef.current = null;
    pendingConflictRefreshRef.current = null;
    retryingSubmissionRef.current = false;
    submissionRetrySeqRef.current += 1;
    pendingQuestionTargetRevisionRef.current = null;
    setSelectedAgentId(null);
    setSelectedBriefingId(null);
    setExpandedThreadsByTurnId({});
    showNewReplyPillRef.current = false;
    setShowNewReplyPill(false);
    isNearBottomRef.current = true;
    previousContributionCountRef.current = null;
    setMobilePanel("wire");
    setSideTab("brief");
    setInspectedBotPrincipalId(null);
    setAskDraft({ text: "" });
    setPendingQuestion(null);
    setPendingMandateLabel(null);
    setDismissedUnsupportedId(null);
    setDismissedThreadError(false);
    setLocalPanelErrors({});
    setLocalRetryingPanels({});
    setRetryingRoom(false);
    setRetryingSubmission(false);
    setAnnouncement("");
  }, [roomId]);

  // Sync latestRevisionRef and clear pendingQuestion once the authoritative snapshot converges.
  useEffect(() => {
    latestRevisionRef.current = snapshotRevision;
    const targetRevision = pendingQuestionTargetRevisionRef.current;
    if (
      targetRevision !== null &&
      snapshotRevision !== null &&
      snapshotRevision >= targetRevision
    ) {
      pendingQuestionTargetRevisionRef.current = null;
      setPendingQuestion(null);
    }
  }, [snapshotRevision]);

  // Follow newly published current briefing versions automatically after re-briefs or idle -> v1 filings.
  useEffect(() => {
    if (!hasHydratedSnapshotRef.current) {
      if (desk.snapshot !== null) {
        hasHydratedSnapshotRef.current = true;
        previousCurrentBriefingIdRef.current = currentBriefingId;
      }
      return;
    }

    const previousId = previousCurrentBriefingIdRef.current;
    previousCurrentBriefingIdRef.current = currentBriefingId;

    if (currentBriefingId === null) {
      return;
    }
    if (previousId !== currentBriefingId) {
      progressHandledRef.current = true;
      setSelectedBriefingId(currentBriefingId);
      pendingQuestionTargetRevisionRef.current = null;
      setPendingQuestion(null);
      pendingMandateLabelRef.current = null;
      setPendingMandateLabel(null);
      const verdicts: readonly WireVerdictArtifact[] = desk.snapshot
        ? desk.snapshot.artifacts.filter(
            (artifact): artifact is WireVerdictArtifact => artifact.kind === "verdict",
          )
        : [];
      const matchedVerdict = matchVerdictForBriefing(
        desk.currentBriefing,
        verdicts,
        desk.currentVerdict,
      );
      const stance = matchedVerdict?.stance_label?.trim();
      enqueueAnnouncement(
        stance
          ? `Briefing v${currentBriefingVersion ?? 1} published: ${stance}.`
          : `Briefing v${currentBriefingVersion ?? 1} published.`,
        "filing",
      );
    }
  }, [currentBriefingId, currentBriefingVersion, desk.currentBriefing, desk.currentVerdict, desk.snapshot]);

  // Clear local panel error once the authoritative artifact arrives.
  useEffect(() => {
    setLocalPanelErrors((current) => {
      let changed = false;
      const next: Record<string, WireProblem | undefined> = { ...current };
      if (currentMandate && next.mandate) {
        delete next.mandate;
        changed = true;
      }
      if (currentBook && next.book) {
        delete next.book;
        changed = true;
      }
      if (currentLedger && next.ledger) {
        delete next.ledger;
        changed = true;
      }
      return changed ? (next as NightWirePanelErrors) : current;
    });
  }, [currentBook, currentLedger, currentMandate]);

  // A first filing also loads the mandate. Only announce changes to an existing summary.
  const mandateSummary = mandateSummaryText(currentMandate);
  useEffect(() => {
    const previous = previousMandateSummaryRef.current;
    previousMandateSummaryRef.current = mandateSummary;
    if (previous && mandateSummary && previous !== mandateSummary) {
      enqueueAnnouncement(mandateSummary, "mandate-summary");
    }
  }, [roomId, mandateSummary]);

  // Fast filings should speak the result once, without stale progress competing with it.
  const mandateLabel = resolveMandateBandLabel(currentMandate);
  useEffect(() => {
    if (!isSubmitting && !filingActive && !isRebriefing) {
      progressHandledRef.current = false;
      return;
    }
    // A filing can outlive its POST, or publish via SSE before the POST settles.
    if (progressHandledRef.current) return;
    const progress = setTimeout(() => {
      progressHandledRef.current = true;
      if (!isRebriefing || (!currentBriefingId && !pendingMandateLabelRef.current)) {
        enqueueAnnouncement("The desk is reading your question.", "filing");
      } else {
        const label = pendingMandateLabelRef.current ?? mandateLabel;
        enqueueAnnouncement(
          label
            ? `Re-briefing the desk for ${label} mandate.`
            : "Re-briefing the desk for updated mandate.",
          "filing",
        );
      }
    }, 300);
    return () => clearTimeout(progress);
  }, [roomId, isSubmitting, filingActive, isRebriefing, currentBriefingId, mandateLabel]);

  useEffect(() => {
    const extractedProblem = extractWireProblem(
      submissionProblem,
      "Filing failed",
      "submission_failed",
      "The desk could not file this question.",
    );
    const hasThreadFailure = Boolean(
      threadError || (extractedProblem && !isInlineValidationProblem(extractedProblem)),
    );
    if (hasThreadFailure && !previousThreadFailedRef.current) {
      enqueueAnnouncement("Desk filing failed. You can retry or edit your question.", "filing");
    }
    previousThreadFailedRef.current = hasThreadFailure;

    const visibleUnsupportedId =
      !isSubmitting &&
      !isRebriefing &&
      !hasThreadFailure &&
      activeUnsupportedId !== null &&
      activeUnsupportedId !== dismissedUnsupportedIdRef.current
        ? activeUnsupportedId
        : null;
    if (visibleUnsupportedId !== null && previousUnsupportedIdRef.current !== visibleUnsupportedId) {
      enqueueAnnouncement(
        "This question is outside the demo. Your draft is still available.",
        "filing",
      );
    }
    previousUnsupportedIdRef.current = visibleUnsupportedId;
  }, [
    activeUnsupportedId,
    isRebriefing,
    isSubmitting,
    submissionProblem,
    threadError,
  ]);

  // D004 conditional auto-scroll: decide from pre-append near-bottom state (<= 120px);
  // auto-scroll when parked near bottom, else preserve scroll position and show "↓ New reply" jump pill.
  const contributionCount = desk.snapshot?.contributions.length ?? null;
  useEffect(() => {
    if (contributionCount === null) {
      return;
    }
    const previousCount = previousContributionCountRef.current;
    previousContributionCountRef.current = contributionCount;
    if (previousCount === null || contributionCount <= previousCount) {
      return;
    }
    const scroller = wireScrollRef.current;
    if (!scroller) {
      return;
    }
    if (isNearBottomRef.current) {
      const reduced =
        typeof window !== "undefined" &&
        typeof window.matchMedia === "function" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      const targetTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
      if (typeof scroller.scrollTo === "function") {
        scroller.scrollTo({ top: targetTop, behavior: reduced ? "auto" : "smooth" });
      } else {
        scroller.scrollTop = targetTop;
      }
      isNearBottomRef.current = true;
      showNewReplyPillRef.current = false;
      setShowNewReplyPill(false);
    } else if (scroller.scrollHeight > scroller.clientHeight + 120) {
      showNewReplyPillRef.current = true;
      setShowNewReplyPill(true);
    } else {
      isNearBottomRef.current = true;
      showNewReplyPillRef.current = false;
      setShowNewReplyPill(false);
    }
  }, [contributionCount]);

  // Clear jump pill after any layout change (thread collapse, filter, version switch) that removes overflow.
  useEffect(() => {
    if (!showNewReplyPillRef.current) {
      return;
    }
    const scroller = wireScrollRef.current;
    if (scroller && scroller.scrollHeight <= scroller.clientHeight + 120) {
      isNearBottomRef.current = true;
      showNewReplyPillRef.current = false;
      setShowNewReplyPill(false);
    }
  });

  const handleMainElement = (element: HTMLElement | null) => {
    mainRef.current = element;
  };

  const handleWireScrollElement = (element: HTMLElement | null) => {
    wireScrollRef.current = element;
  };

  const handleLedeCardElement = (element: HTMLElement | null) => {
    ledeCardRef.current = element;
  };

  const handleWireScroll = () => {
    const scroller = wireScrollRef.current;
    if (!scroller) {
      return;
    }
    const distanceFromBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
    const nearBottom = distanceFromBottom <= 120;
    isNearBottomRef.current = nearBottom;
    if (nearBottom) {
      showNewReplyPillRef.current = false;
      setShowNewReplyPill(false);
    }
  };

  const handleToggleThreadExpand = (turnId: string) => {
    setExpandedThreadsByTurnId((current) => {
      const summary = desk.snapshot?.thread_summaries?.find((item) => item.turn_id === turnId);
      const currentVal = Object.hasOwn(current, turnId)
        ? Boolean(current[turnId])
        : summary
          ? !summary.default_collapsed
          : false;
      return {
        ...current,
        [turnId]: !currentVal,
      };
    });
  };

  const handleJumpToPinned = () => {
    const card = ledeCardRef.current;
    if (!card) {
      return;
    }
    const reduced =
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (typeof card.scrollIntoView === "function") {
      card.scrollIntoView({ behavior: reduced ? "auto" : "smooth", block: "start" });
    }
    card.focus();
  };

  const handleJumpToLatestReply = () => {
    const scroller = wireScrollRef.current;
    if (scroller) {
      const reduced =
        typeof window !== "undefined" &&
        typeof window.matchMedia === "function" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      const targetTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
      if (typeof scroller.scrollTo === "function") {
        scroller.scrollTo({ top: targetTop, behavior: reduced ? "auto" : "smooth" });
      } else {
        scroller.scrollTop = targetTop;
      }
      isNearBottomRef.current = true;
    }
    showNewReplyPillRef.current = false;
    setShowNewReplyPill(false);
  };

  const handleAskInputElement = (element: HTMLInputElement | null) => {
    askInputRef.current = element;
  };

  const changePanel = (panel: DeskPanel) => {
    setMobilePanel(panel);
    requestAnimationFrame(() => {
      if (panel === "wire") {
        mainRef.current?.focus();
        return;
      }
      const region = mainRef.current?.parentElement?.querySelector<HTMLElement>(
        panel === "side" ? ".nightwire-side" : ".nightwire-desk",
      );
      const selectedTab = region?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
      (selectedTab ?? region)?.focus();
    });
  };

  const handleSkipToWire = () => {
    mainRef.current?.focus();
  };

  const handleDismissAssetNotice = (signature: string) => {
    setDismissedAssetKey(signature);
  };

  const handleSelectAgent = (principalId: string | null) => {
    if (mobilePanel === "desk") changePanel("wire");
    activeAgentFilterRef.current = principalId;
    setSelectedAgentId(principalId);
    if (principalId === null) {
      enqueueAnnouncement("Showing all dispatches.", "filter");
      return;
    }
    const matched = (desk.snapshot?.participants ?? []).find(
      (item) => item.principal_id === principalId,
    );
    const label = (matched?.callsign?.trim() || matched?.display_name || "specialist").toUpperCase();
    enqueueAnnouncement(`Filtered dispatches to ${label}.`, "filter");
  };

  const handleClearFilter = () => {
    if (activeAgentFilterRef.current !== null) {
      handleSelectAgent(null);
    }
  };

  const handleSelectBriefing = (artifactId: string) => {
    if (activeUnsupportedId !== null) {
      dismissedUnsupportedIdRef.current = activeUnsupportedId;
      setDismissedUnsupportedId(activeUnsupportedId);
    }
    pendingQuestionTargetRevisionRef.current = null;
    setPendingQuestion(null);
    setSelectedBriefingId(artifactId);
    const chosen = desk.briefingVersions.find((item) => item.artifact_id === artifactId);
    if (chosen) {
      enqueueAnnouncement(
        chosen.status === "current"
          ? `Viewing current briefing v${chosen.version}.`
          : `Viewing preserved briefing v${chosen.version}.`,
        "history",
      );
    }
  };

  const handlePrefillDraft = (prompt: string) => {
    pendingRetrySubmissionRef.current = null;
    pendingConflictRefreshRef.current = null;
    setAskDraft({ text: prompt });
    if (mobilePanel === "side") {
      setMobilePanel("wire");
      requestAnimationFrame(() => askInputRef.current?.focus());
    } else {
      askInputRef.current?.focus();
    }
  };

  const handleAskDraftChange = (nextValue: string) => {
    setAskDraft({ text: nextValue });
    const problem = extractWireProblem(
      desk.submissionProblem,
      "Filing failed",
      "submission_failed",
      "The desk could not file this question.",
    );
    if (isInlineValidationProblem(problem)) {
      desk.clearSubmissionProblem();
    }
  };

  const executeSubmission = async (
    request: NightWireSubmissionRequestView,
  ): Promise<boolean> => {
    const myEpoch = roomEpochRef.current;
    setDismissedThreadError(false);
    setPendingQuestion(request.prompt);
    pendingQuestionTargetRevisionRef.current = null;
    pendingConflictRefreshRef.current = null;
    if (activeUnsupportedId !== null) {
      dismissedUnsupportedIdRef.current = activeUnsupportedId;
      setDismissedUnsupportedId(activeUnsupportedId);
    }

    try {
      const result = await desk.submitPrompt(request);
      if (!mountedRef.current || roomEpochRef.current !== myEpoch) {
        return false;
      }
      pendingRetrySubmissionRef.current = null;

      if (result.status === "filed") {
        dismissedUnsupportedIdRef.current = null;
        setDismissedUnsupportedId(null);
        if (request.starter_id == null && askDraft.text.trim() === request.prompt) {
          setAskDraft((current) => current === askDraft ? { text: "" } : current);
        }
        // Check latestRevisionRef (not closed-over desk.revision) because submitPrompt awaits refresh.
        if (latestRevisionRef.current !== null && latestRevisionRef.current >= result.revision) {
          pendingQuestionTargetRevisionRef.current = null;
          setPendingQuestion(null);
        } else {
          pendingQuestionTargetRevisionRef.current = result.revision;
        }
        return true;
      }

      // Honest scope sheet: keep the reader's prompt in the ask bar so they can refine it,
      // and allow the new unsupported submission_id to render cleanly.
      dismissedUnsupportedIdRef.current = null;
      setDismissedUnsupportedId(null);
      pendingQuestionTargetRevisionRef.current = null;
      return true;
    } catch (error) {
      if (!mountedRef.current || roomEpochRef.current !== myEpoch) {
        return false;
      }
      const problem = extractWireProblem(
        error,
        "Filing failed",
        "submission_failed",
        "The desk could not file this question.",
      );
      if (isInlineValidationProblem(problem)) {
        pendingRetrySubmissionRef.current = null;
      } else if (problem?.status === 409) {
        // On 409 revision conflict, store the refresh promise so immediate retries await fresh revision.
        pendingRetrySubmissionRef.current = {
          request,
          reuseIdempotencyKey: false,
        };
        const refreshPromise = desk.refresh().catch(() => null);
        pendingConflictRefreshRef.current = refreshPromise;
        void refreshPromise.then((refreshed) => {
          if (pendingConflictRefreshRef.current === refreshPromise) {
            pendingConflictRefreshRef.current = null;
          }
          if (mountedRef.current && roomEpochRef.current === myEpoch && refreshed) {
            latestRevisionRef.current = refreshed.revision;
          }
        });
      } else {
        // Transient 5xx/network failure: preserve exact request and idempotency_key for safe retry.
        pendingRetrySubmissionRef.current = {
          request,
          reuseIdempotencyKey: true,
        };
      }
      pendingQuestionTargetRevisionRef.current = null;
      setPendingQuestion(null);
      return false;
    }
  };

  const handleAskSubmit = async (payload: AskZoneSubmitPayload): Promise<boolean> => {
    if (retryingSubmissionRef.current || desk.isSubmitting) {
      return false;
    }
    idempotencySeqRef.current += 1;
    const request = buildSubmissionRequest(
      payload,
      buildIdempotencyKey("sub", idempotencySeqRef.current),
      latestRevisionRef.current,
    );
    return executeSubmission(request);
  };

  const handleRetryFailedSubmission = () => {
    if (retryingSubmissionRef.current || desk.isSubmitting) {
      return;
    }
    const pending = pendingRetrySubmissionRef.current;
    if (pending) {
      const myEpoch = roomEpochRef.current;
      const myRetrySeq = submissionRetrySeqRef.current + 1;
      submissionRetrySeqRef.current = myRetrySeq;
      // A starter submits its own prompt. The text field may contain an unrelated draft.
      const editedDraft = pending.request.starter_id == null ? askDraft.text.trim() : "";
      const draftWasEdited = editedDraft.length > 0 && editedDraft !== pending.request.prompt;

      retryingSubmissionRef.current = true;
      setRetryingSubmission(true);
      void (async () => {
        try {
          if (draftWasEdited) {
            const refreshPromise = pendingConflictRefreshRef.current;
            const refreshed = refreshPromise ? await refreshPromise : null;
            if (
              !mountedRef.current ||
              roomEpochRef.current !== myEpoch ||
              submissionRetrySeqRef.current !== myRetrySeq
            ) {
              return;
            }
            const revision = refreshed?.revision ?? latestRevisionRef.current;
            const editedPayload = buildAskSubmitPayload(
              editedDraft,
              null,
              refreshed?.participants ?? desk.snapshot?.participants ?? [],
            );
            idempotencySeqRef.current += 1;
            const editedRequest = buildSubmissionRequest(
              editedPayload,
              buildIdempotencyKey("sub", idempotencySeqRef.current),
              revision,
            );
            await executeSubmission(editedRequest);
            return;
          }

          if (pending.reuseIdempotencyKey) {
            await executeSubmission(pending.request);
            return;
          }

          const refreshPromise = pendingConflictRefreshRef.current;
          const refreshed = refreshPromise ? await refreshPromise : null;
          if (
            !mountedRef.current ||
            roomEpochRef.current !== myEpoch ||
            submissionRetrySeqRef.current !== myRetrySeq
          ) {
            return;
          }
          const revision = refreshed?.revision ?? latestRevisionRef.current;
          idempotencySeqRef.current += 1;
          const refreshedRequest = buildRefreshedSubmissionRequest(
            pending.request,
            buildIdempotencyKey("sub", idempotencySeqRef.current),
            revision,
          );
          await executeSubmission(refreshedRequest);
        } finally {
          if (
            mountedRef.current &&
            roomEpochRef.current === myEpoch &&
            submissionRetrySeqRef.current === myRetrySeq
          ) {
            retryingSubmissionRef.current = false;
            setRetryingSubmission(false);
          }
        }
      })();
      return;
    }
    setDismissedThreadError(true);
    desk.clearSubmissionProblem();
    void desk.refresh().catch(() => undefined);
  };

  const handleDismissThreadError = () => {
    if (activeUnsupportedId !== null) {
      dismissedUnsupportedIdRef.current = activeUnsupportedId;
      setDismissedUnsupportedId(activeUnsupportedId);
    }
    pendingQuestionTargetRevisionRef.current = null;
    setPendingQuestion(null);
    pendingRetrySubmissionRef.current = null;
    pendingConflictRefreshRef.current = null;
    submissionRetrySeqRef.current += 1;
    retryingSubmissionRef.current = false;
    setRetryingSubmission(false);
    setDismissedThreadError(true);
    desk.clearSubmissionProblem();
  };

  const handleUpdateMandate = async (
    patch: MandateUpdatePatch,
  ): Promise<MandateUpdateResultView> => {
    const myEpoch = roomEpochRef.current;
    idempotencySeqRef.current += 1;
    const targetBandLabel = patch.risk_band
      ? resolveMandateBandLabel(desk.currentMandate, patch.risk_band)
      : resolveMandateBandLabel(desk.currentMandate);
    pendingMandateLabelRef.current = targetBandLabel;
    setPendingMandateLabel(targetBandLabel);
    setDismissedThreadError(false);

    try {
      const result = await desk.updateMandate(
        buildMandateUpdateRequest(
          patch,
          buildIdempotencyKey("mnd", idempotencySeqRef.current),
          latestRevisionRef.current,
        ),
      );
      if (mountedRef.current && roomEpochRef.current === myEpoch && !result.changed) {
        pendingMandateLabelRef.current = null;
        setPendingMandateLabel(null);
      }
      return result;
    } catch (error) {
      if (mountedRef.current && roomEpochRef.current === myEpoch) {
        pendingMandateLabelRef.current = null;
        setPendingMandateLabel(null);
      }
      throw error;
    }
  };

  const handleRetryRoom = () => {
    const myEpoch = roomEpochRef.current;
    const mySeq = roomRetrySeqRef.current + 1;
    roomRetrySeqRef.current = mySeq;
    setRetryingRoom(true);
    void desk
      .refresh()
      .catch(() => undefined)
      .finally(() => {
        if (
          mountedRef.current &&
          roomEpochRef.current === myEpoch &&
          roomRetrySeqRef.current === mySeq
        ) {
          setRetryingRoom(false);
        }
      });
  };

  const handleRetryPanel = (panel: NightWireIsolatedPanelKey) => {
    const myEpoch = roomEpochRef.current;
    const mySeq = panelRetrySeqRef.current[panel] + 1;
    panelRetrySeqRef.current[panel] = mySeq;
    setLocalRetryingPanels((current) => ({ ...current, [panel]: true }));
    const label = PANEL_LABELS[panel];
    const action = onRetryPanel ? onRetryPanel(panel) : desk.refresh();
    void Promise.resolve(action)
      .then(() => {
        if (
          !mountedRef.current ||
          roomEpochRef.current !== myEpoch ||
          panelRetrySeqRef.current[panel] !== mySeq
        ) {
          return;
        }
        setLocalPanelErrors((current) => {
          if (!current[panel]) {
            return current;
          }
          const next = { ...current };
          delete next[panel];
          return next;
        });
        enqueueAnnouncement(`${label} panel refreshed.`, panel, myEpoch);
      })
      .catch((error: unknown) => {
        if (
          !mountedRef.current ||
          roomEpochRef.current !== myEpoch ||
          panelRetrySeqRef.current[panel] !== mySeq
        ) {
          return;
        }
        const problem = extractWireProblem(
          error,
          `${label} unavailable`,
          `${panel}_unavailable`,
          `Unable to reload ${label.toLowerCase()}.`,
        );
        if (problem) {
          setLocalPanelErrors((current) => ({ ...current, [panel]: problem }));
          enqueueAnnouncement(`${label} panel is unavailable.`, panel, myEpoch);
        }
      })
      .finally(() => {
        if (
          mountedRef.current &&
          roomEpochRef.current === myEpoch &&
          panelRetrySeqRef.current[panel] === mySeq
        ) {
          setLocalRetryingPanels((current) => ({ ...current, [panel]: false }));
        }
      });
  };

  // Report live room metadata (roomId, title, revision, principalId) to the root shell.
  const activeSnapshotRoomTitle = desk.snapshot?.room.title ?? null;
  const activeSnapshotRoomRevision = desk.snapshot?.room.revision ?? desk.revision ?? 1;
  const activeSessionPrincipalId = desk.session?.principal.principal_id ?? null;

  useEffect(() => {
    if (!onActiveRoomChange || !roomId) {
      return;
    }
    onActiveRoomChange({
      roomId,
      roomTitle: activeSnapshotRoomTitle,
      roomRevision: activeSnapshotRoomRevision,
      roomExpiresAt: null,
      principalId: activeSessionPrincipalId,
    });
  }, [
    activeSessionPrincipalId,
    activeSnapshotRoomRevision,
    activeSnapshotRoomTitle,
    onActiveRoomChange,
    roomId,
  ]);

  const handleInspectBotSpec = (principalId: string) => {
    setInspectedBotPrincipalId(principalId);
    setSideTab("bot_spec");
    if (mobilePanel === "desk") {
      setMobilePanel("side");
      requestAnimationFrame(() => sideTabRefs.current.bot_spec?.focus());
    }
  };

  const handleSideTabButtonRef = (
    tab: "brief" | "bot_spec",
    element: HTMLButtonElement | null,
  ) => {
    sideTabRefs.current[tab] = element;
  };

  const handleFocusSideTab = (tab: "brief" | "bot_spec") => {
    sideTabRefs.current[tab]?.focus();
  };

  return (
    <NightWireWorkspacePresentation
      productName={productName}
      desk={desk}
      assetState={assetState}
      privacyTrigger={privacyTrigger}
      rooms={rooms}
      onSelectRoom={onSelectRoom}
      onOpenCreateRoom={onOpenCreateRoom}
      bots={bots}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      onCancelRun={onCancelRun}
      onRefreshRuntimeState={onRefreshRuntimeState}
      mobilePanel={mobilePanel}
      onChangePanel={changePanel}
      sideTabsId={sideTabsId}
      sideTab={sideTab}
      inspectedBotPrincipalId={inspectedBotPrincipalId}
      onSelectSideTab={setSideTab}
      onSideTabButtonRef={handleSideTabButtonRef}
      onFocusSideTab={handleFocusSideTab}
      onInspectBotSpec={handleInspectBotSpec}
      externalPanelErrors={panelErrors}
      externalRetryingPanels={retryingPanels}
      externalThreadError={threadError}
      selectedAgentId={selectedAgentId}
      selectedBriefingId={selectedBriefingId}
      expandedThreadsByTurnId={expandedThreadsByTurnId}
      showNewReplyPill={showNewReplyPill}
      askDraft={askDraft.text}
      pendingQuestion={pendingQuestion}
      pendingMandateLabel={pendingMandateLabel}
      dismissedUnsupportedId={dismissedUnsupportedId}
      dismissedThreadError={dismissedThreadError}
      dismissedAssetKey={dismissedAssetKey}
      localPanelErrors={localPanelErrors}
      localRetryingPanels={localRetryingPanels}
      retryingRoom={retryingRoom}
      retryingSubmission={retryingSubmission}
      announcement={announcement}
      onMainElement={handleMainElement}
      onWireScrollElement={handleWireScrollElement}
      onLedeCardElement={handleLedeCardElement}
      onAskInputElement={handleAskInputElement}
      onWireScroll={handleWireScroll}
      onToggleThreadExpand={handleToggleThreadExpand}
      onJumpToPinned={handleJumpToPinned}
      onJumpToLatestReply={handleJumpToLatestReply}
      onSkipToWire={handleSkipToWire}
      onDismissAssetNotice={handleDismissAssetNotice}
      onSelectAgent={handleSelectAgent}
      onClearFilter={handleClearFilter}
      onSelectBriefing={handleSelectBriefing}
      onPrefillDraft={handlePrefillDraft}
      onAskDraftChange={handleAskDraftChange}
      onAskSubmit={handleAskSubmit}
      onRetryFailedSubmission={handleRetryFailedSubmission}
      onDismissThreadError={handleDismissThreadError}
      onUpdateMandate={handleUpdateMandate}
      onRetryRoom={handleRetryRoom}
      onRetryPanel={handleRetryPanel}
    />
  );
}

/**
 * Complete Night Wire workspace wired end-to-end through `useNightWireDesk`
 * (authenticated REST + fetch-based SSE + monotonic watermark + polling fallback).
 */
export function NightWireWorkspace({
  roomId,
  principalId,
  productName = "TerminalQ",
  baseUrl,
  initialSnapshot = null,
  initialSession = null,
  loadSession = true,
  pollingIntervalMs,
  reconnectDelaysMs,
  assetState,
  privacyTrigger,
  rooms,
  onSelectRoom,
  onOpenCreateRoom,
  bots,
  activeRuns,
  busyRunIds,
  cancelConflictByRunId,
  onCancelRun,
  onRefreshRuntimeState,
  onActiveRoomChange,
  onAuthorizationLost,
  panelErrors,
  retryingPanels,
  threadError = null,
  onRetryPanel,
}: NightWireWorkspaceProps) {
  const desk = useNightWireDesk({
    roomId,
    principalId,
    baseUrl,
    initialSnapshot: initialSnapshot as DeepMutable<NightWireWorkspaceSnapshot> | null,
    initialSession,
    loadSession,
    pollingIntervalMs,
    reconnectDelaysMs,
    onAuthorizationLost,
  });

  return (
    <NightWireWorkspaceView
      productName={productName}
      desk={desk}
      assetState={assetState}
      privacyTrigger={privacyTrigger}
      rooms={rooms}
      onSelectRoom={onSelectRoom}
      onOpenCreateRoom={onOpenCreateRoom}
      bots={bots}
      activeRuns={activeRuns}
      busyRunIds={busyRunIds}
      cancelConflictByRunId={cancelConflictByRunId}
      onCancelRun={onCancelRun}
      onRefreshRuntimeState={onRefreshRuntimeState}
      onActiveRoomChange={onActiveRoomChange}
      panelErrors={panelErrors}
      retryingPanels={retryingPanels}
      threadError={threadError}
      onRetryPanel={onRetryPanel}
    />
  );
}
