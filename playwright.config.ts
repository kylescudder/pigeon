import { defineConfig } from "@playwright/test";

const port = Number(process.env.PIGEON_E2E_PORT ?? 1422);
const recordEvidence = process.env.PIGEON_E2E_EVIDENCE === "1";
const artifacts = process.env.PIGEON_E2E_ARTIFACTS ?? "evidence/playwright";

export default defineConfig({
  testDir: "./tests/e2e",
  fullyParallel: true,
  forbidOnly: Boolean(process.env.CI),
  retries: 0,
  outputDir: `${artifacts}/results`,
  reporter: [
    ["list"],
    // tests/e2e/verify-results.ts checks this after every full run.
    ["json", { outputFile: `${artifacts}/results.json` }],
    ["html", { outputFolder: `${artifacts}/report`, open: "never" }],
  ],
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    trace: "retain-on-failure",
    screenshot: recordEvidence ? "on" : "only-on-failure",
    // Pace browser input for legible evidence, preserving the recording timing.
    launchOptions: recordEvidence ? { slowMo: 150 } : {},
  },
  projects: [
    {
      name: "desktop-dark",
      use: {
        browserName: "chromium",
        viewport: { width: 1440, height: 900 },
        video: recordEvidence ? { mode: "on", size: { width: 1440, height: 900 } } : "off",
        colorScheme: "dark",
      },
    },
    {
      name: "desktop-light",
      use: {
        browserName: "chromium",
        viewport: { width: 1000, height: 1100 },
        video: recordEvidence ? { mode: "on", size: { width: 1000, height: 1100 } } : "off",
        colorScheme: "light",
      },
    },
    {
      name: "narrow-dark",
      use: {
        browserName: "chromium",
        viewport: { width: 390, height: 844 },
        video: recordEvidence ? { mode: "on", size: { width: 390, height: 844 } } : "off",
        colorScheme: "dark",
      },
    },
  ],
  webServer: {
    command: "bun run build && bun tests/e2e/serve.ts",
    url: `http://127.0.0.1:${port}`,
    reuseExistingServer: false,
  },
});
