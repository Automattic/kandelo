import { playwrightRun, playwrightPort } from "../../../../../tests/playwright-run";
import { browserStorageHome } from "../../../../../apps/browser-demos/playwright-storage";
import { defineConfig } from "@playwright/test";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const run = playwrightRun(__dirname);
const phpBrowserTestPort = await playwrightPort(process.env.PHP_BROWSER_TEST_PORT);
process.env.PHP_BROWSER_TEST_PORT = String(phpBrowserTestPort);
const silentAudio = process.env.KANDELO_PLAYWRIGHT_AUDIBLE_AUDIO !== "1";

export default defineConfig({
  ...run,
  testDir: __dirname,
  testMatch: "php-browser.spec.ts",
  timeout: 180_000,
  use: {
    baseURL: `http://127.0.0.1:${phpBrowserTestPort}`,
  },
  webServer: {
    command: `npx vite --config ${join(__dirname, "vite.config.ts")} --host 127.0.0.1 --port ${phpBrowserTestPort} --strictPort`,
    port: phpBrowserTestPort,
    reuseExistingServer: false,
    timeout: 30_000,
  },
  projects: [
    {
      name: "chromium",
      use: {
        browserName: "chromium",
        launchOptions: {
          args: silentAudio ? ["--mute-audio"] : [],
          ignoreDefaultArgs: silentAudio ? undefined : ["--mute-audio"],
        },
      },
    },
    {
      name: "firefox",
      use: {
        browserName: "firefox",
        launchOptions: {
          firefoxUserPrefs: silentAudio ? { "media.volume_scale": "0.0" } : {},
        },
      },
    },
    {
      name: "webkit",
      use: {
        browserName: "webkit",
        launchOptions: process.platform === "darwin"
          ? { env: { ...process.env, CFFIXED_USER_HOME: browserStorageHome("webkit") } }
          : {},
      },
    },
  ],
});
