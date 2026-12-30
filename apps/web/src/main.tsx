import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";
import { NativeWorkspace } from "./accounts/NativeWorkspace";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("TerminalQ web root element is missing");
}

createRoot(rootElement).render(
  <StrictMode>
    {rootElement.dataset.auth === "accounts" ? <NativeWorkspace productName="TerminalQ" /> : <App productName="TerminalQ" />}
  </StrictMode>,
);
