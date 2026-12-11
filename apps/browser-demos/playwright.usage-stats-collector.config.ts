import { join } from "node:path";
import { defineConfig } from "@playwright/test";
import base from "./playwright.usage-stats.config";
import type { KandeloWorkerOptions } from "./playwright-test";
import { playwrightPort } from "../../tests/playwright-run";

/**
 * Opt-in, local only: a booted computer in a real browser, through the real
 * PHP collector into real MariaDB. Needs PHP and MariaDB from Nix and a
 * partial image, neither of which browser demos CI provides:
 *
 *   ./run.sh partial shell
 *   KANDELO_SIGNALLING_TEST_TOOLS="$(nix build --impure --no-link --print-out-paths \
 *     -f apps/signalling/spacefast/test/tools.nix)" \
 *     npx playwright test --config playwright.usage-stats-collector.config.ts --project=chromium
 */
const collectorPort = await playwrightPort(process.env.KANDELO_USAGE_STATS_COLLECTOR_PORT);
// Config reloads in workers and the global setup must agree on the port.
process.env.KANDELO_USAGE_STATS_COLLECTOR_PORT = String(collectorPort);

const server = base.webServer;
if (!server || Array.isArray(server)) throw new Error("usage-stats specs need the development server");
const setups = [base.globalSetup].flat().filter((entry): entry is string => typeof entry === "string");

export default defineConfig<{}, KandeloWorkerOptions>({
  ...base,
  testMatch: "usage-stats-collector.spec.ts",
  globalSetup: [...setups, join(import.meta.dirname, "test/support/usage-stats-collector-setup.ts")],
  // Booting a computer from a cold cache takes longer than the default.
  timeout: 600_000,
  webServer: {
    ...server,
    env: { ...server.env, KANDELO_USAGE_STATS_FORWARD: `http://127.0.0.1:${collectorPort}/` },
  },
});
