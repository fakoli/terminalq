import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { TerminalQApp } from "./TerminalQApp";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("TerminalQ web root element is missing");
}

createRoot(rootElement).render(
  <StrictMode>
    <TerminalQApp productName="TerminalQ" />
  </StrictMode>,
);
