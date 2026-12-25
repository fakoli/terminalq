import { TerminalQApp } from "./TerminalQApp";

export interface AppProps {
  readonly productName: string;
}

export function App({ productName }: AppProps) {
  return <TerminalQApp productName={productName} />;
}
