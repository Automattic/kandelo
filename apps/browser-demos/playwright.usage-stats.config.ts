import { join } from "node:path";
import { defineConfig } from "@playwright/test";
import base from "./playwright.config";
import type { KandeloWorkerOptions } from "./playwright-test";

/**
 * Anonymous usage counting in a real browser: the app counts and a
 * recorder on the same dev server keeps every request body
 * (vite.usage-stats-test.config.ts). It needs no product image, so it runs
 * in browser demos CI on all three engines. The collector's PHP and SQL are
 * tested against real MariaDB by apps/usage-stats.
 *
 *   npx playwright test --config playwright.usage-stats.config.ts
 */
const server = base.webServer;
if (!server || Array.isArray(server) || server.port === undefined) {
  throw new Error("usage-stats specs need the ordinary development server");
}

export default defineConfig<{}, KandeloWorkerOptions>({
  ...base,
  testMatch: "usage-stats.spec.ts",
  testIgnore: [],
  // One recorder serves every test, so tests must not overlap.
  workers: 1,
  fullyParallel: false,
  webServer: {
    ...server,
    command: `npx vite --config ${join(import.meta.dirname, "vite.usage-stats-test.config.ts")} --host 127.0.0.1 --port ${server.port} --strictPort`,
  },
});
