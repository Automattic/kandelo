import { defineConfig } from "./playwright-test";
import { playwrightRun } from "../../tests/playwright-run";

const run = playwrightRun(import.meta.dirname);

export default defineConfig({
  testDir: "./test",
  testMatch: [
    "grouped-sdk-execution.spec.ts",
    "grouped-root-launch.spec.ts",
    "signal-checkpoint.spec.ts",
  ],
  workers: 1,
  reporter: "list",
  outputDir: run.outputDir,
  globalTeardown: run.globalTeardown,
  projects: (["chromium", "firefox", "webkit"] as const).map(name => ({ name, use: { browserName: name } })),
});
