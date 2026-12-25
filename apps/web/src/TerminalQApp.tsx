import "./styles/tokens.css";
import "./styles/global.css";

import { NightWireShell } from "./components/NightWireShell";
import { useLastRoom } from "./hooks/useLastRoom";
import type { LastRoomState } from "./hooks/useLastRoom";
import { useShellAssets } from "./hooks/useShellAssets";
import type { ShellAssetState } from "./hooks/useShellAssets";
import {
  NightWireWorkspace,
  type NightWirePanelErrors,
  type NightWireRetryingPanels,
  type NightWireWorkspaceSession,
  type NightWireWorkspaceSnapshot,
} from "./nightwire/NightWireWorkspace";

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
 * general-profile rooms on `NightWireShell`.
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

export function TerminalQAppView({
  productName,
  state,
  assetState,
  nightWireOptions,
}: TerminalQAppViewProps) {
  if (state.status === "ready" && isNightWireWorkspaceSnapshot(state.snapshot, state.roomId)) {
    return (
      <NightWireWorkspace
        productName={productName}
        roomId={state.roomId}
        initialSnapshot={state.snapshot}
        assetState={assetState}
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

  return <NightWireShell productName={productName} state={state} assetState={assetState} />;
}

export interface TerminalQAppProps {
  readonly productName: string;
  readonly nightWireOptions?: NightWireAppOptions;
}

export function TerminalQApp({ productName, nightWireOptions }: TerminalQAppProps) {
  const state = useLastRoom();
  const assetState = useShellAssets();
  return (
    <TerminalQAppView
      productName={productName}
      state={state}
      assetState={assetState}
      nightWireOptions={nightWireOptions}
    />
  );
}
