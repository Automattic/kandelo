import { resolve } from "node:path";
import { defineConfig } from "../../apps/browser-demos/playwright-test";
import { ensureHostBindings } from "../../host/scripts/ensure-bindings.mjs";

ensureHostBindings();

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  outputDir: resolve(import.meta.dirname, "../../.scratch/syscall-round-trip-playwright"),
  workers: 1,
  timeout: 180_000,
  projects: (["chromium", "firefox", "webkit"] as const).map(browserName => ({
    name: browserName,
    use: { browserName },
  })),
});
