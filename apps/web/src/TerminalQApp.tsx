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

/**
 * Identify snapshots carrying enriched Night Wire desk profile fields
 * (starters, specialist callsigns/marks, interactive mandate options, book cap
 * status, conflict-first provenance ledger, or 3-column verdict strip) so
 * `TerminalQApp` mounts `NightWireWorkspace` while preserving compatibility
 * with minimal foundation snapshots and general-profile rooms.
 */
function isNightWireWorkspaceSnapshot(snapshot: LastRoomState["snapshot"]): boolean {
  if (!snapshot || snapshot.room.profile !== "night_wire") {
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
          typeof artifact.source_count === "number"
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
  if (state.status === "ready" && isNightWireWorkspaceSnapshot(state.snapshot)) {
    const seededSnapshot = state.snapshot as unknown as NightWireWorkspaceSnapshot;
    return (
      <NightWireWorkspace
        productName={productName}
        roomId={state.roomId}
        initialSnapshot={seededSnapshot}
        assetState={assetState}
        baseUrl={nightWireOptions?.baseUrl}
        initialSession={nightWireOptions?.initialSession}
        loadSession={nightWireOptions?.loadSession}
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
