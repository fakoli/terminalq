import "./styles/tokens.css";
import "./styles/global.css";

import { NightWireShell } from "./components/NightWireShell";
import { useLastRoom } from "./hooks/useLastRoom";
import type { LastRoomState } from "./hooks/useLastRoom";
import { useShellAssets } from "./hooks/useShellAssets";
import type { ShellAssetState } from "./hooks/useShellAssets";

export interface TerminalQAppViewProps {
  readonly productName: string;
  readonly state: LastRoomState;
  readonly assetState?: ShellAssetState;
}

export function TerminalQAppView({
  productName,
  state,
  assetState,
}: TerminalQAppViewProps) {
  return <NightWireShell productName={productName} state={state} assetState={assetState} />;
}

export interface TerminalQAppProps {
  readonly productName: string;
}

export function TerminalQApp({ productName }: TerminalQAppProps) {
  const state = useLastRoom();
  const assetState = useShellAssets();
  return <TerminalQAppView productName={productName} state={state} assetState={assetState} />;
}
