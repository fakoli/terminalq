import { defineConfig } from "@playwright/test";

const executablePath = process.env.TERMINALQ_CHROMIUM_EXECUTABLE;
const defaultArtifactRoot = process.env.TMPDIR?.replace(/\/+$/, "") || "/tmp";
const artifactDir =
  process.env.TERMINALQ_E2E_ARTIFACT_DIR || `${defaultArtifactRoot}/terminalq-e2e-${process.pid}`;

export default defineConfig({
  testDir: "./e2e",
  outputDir: artifactDir,
  fullyParallel: false,
  workers: 1,
  retries: 0,
  maxFailures: 1,
  timeout: 30_000,
  expect: {
    timeout: 10_000,
  },
  reporter: [["list"]],
  use: {
    viewport: { width: 1440, height: 900 },
    // Keep trace disabled so failure artifacts never persist plaintext bootstrap secrets or session cookies.
    trace: "off",
    screenshot: "only-on-failure",
    actionTimeout: 10_000,
    navigationTimeout: 15_000,
    launchOptions: executablePath ? { executablePath } : undefined,
  },
  projects: [
    {
      name: "chromium",
      use: {
        browserName: "chromium",
      },
    },
  ],
});
