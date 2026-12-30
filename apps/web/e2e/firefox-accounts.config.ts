import { defineConfig } from "@playwright/test";
import defaults from "../playwright.config";

export default defineConfig({
  ...defaults,
  testDir: ".",
  testMatch: "native-accounts.spec.ts",
  projects: [{ name: "firefox", use: { browserName: "firefox" } }],
  use: { ...defaults.use, launchOptions: {}, trace: "off", screenshot: "off", video: "off" },
});
