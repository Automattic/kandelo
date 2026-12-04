import { defineConfig } from "../../../apps/browser-demos/playwright-test";

export default defineConfig({
  testMatch: "program.spec.ts",
  workers: 1,
  outputDir: process.env.KANDELO_PROGRAM_PERF_RESULTS,
  use: { baseURL: process.env.KANDELO_PROGRAM_PERF_URL },
});
