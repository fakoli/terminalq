import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("TerminalQ web root element is missing");
}

createRoot(rootElement).render(
  <StrictMode>
    <main>
      <h1>TerminalQ</h1>
      <p>Synthetic mode scaffold. Rooms, Night Wire panels and evidence arrive in later foundation tasks.</p>
    </main>
  </StrictMode>,
);
