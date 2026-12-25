import "./styles/tokens.css";
import "./styles/global.css";

import { NightWireShell } from "./components/NightWireShell";
import { useLastRoom } from "./hooks/useLastRoom";
import { useShellAssets } from "./hooks/useShellAssets";

export interface AppProps {
  readonly productName: string;
}

export function App({ productName }: AppProps) {
  const state = useLastRoom();
  const assetState = useShellAssets();
  return <NightWireShell productName={productName} state={state} assetState={assetState} />;
}
