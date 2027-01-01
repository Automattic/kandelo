import { defineConfig } from "./playwright-test";
import { playwrightPort, playwrightRun } from "../../tests/playwright-run";

const run = playwrightRun(import.meta.dirname);
const port = await playwrightPort(process.env.KANDELO_GROUPED_SDK_PORT);
// Config reloads in workers must use the server selected by the runner.
process.env.KANDELO_GROUPED_SDK_PORT = String(port);

export default defineConfig({
  testDir: "./test",
  testMatch: ["grouped-sdk-execution.spec.ts", "signal-polls.spec.ts"],
  workers: 1,
  reporter: "list",
  outputDir: run.outputDir,
  globalTeardown: run.globalTeardown,
  use: { baseURL: `http://127.0.0.1:${port}` },
  webServer: {
    command: `node_modules/.bin/vite --config vite.grouped-vfs-test.config.ts --port ${port} --strictPort`,
    url: `http://127.0.0.1:${port}/`,
    reuseExistingServer: false,
    timeout: 60_000,
  },
  projects: (["chromium", "firefox", "webkit"] as const).map(name => ({ name, use: { browserName: name } })),
});
