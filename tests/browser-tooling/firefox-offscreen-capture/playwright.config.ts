import { defineConfig } from "../../../apps/browser-demos/node_modules/@playwright/test/index.mjs";

export default defineConfig({
  testDir: ".",
  testMatch: "repro.spec.ts",
  outputDir: "results",
  workers: 1,
  timeout: 60_000,
  use: {
    browserName: "firefox",
    viewport: { width: 800, height: 600 },
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
});
