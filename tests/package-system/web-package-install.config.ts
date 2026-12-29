import { resolve } from "node:path";
import { defineConfig } from "../playwright-test";

export default defineConfig({
  testDir: import.meta.dirname,
  testMatch: "web-package-install.spec.ts",
  outputDir: resolve(import.meta.dirname, "../../test-results/web-package-install"),
  workers: 1,
  timeout: 120_000,
  projects: (["chromium", "firefox", "webkit"] as const).map((browserName) => ({
    name: browserName,
    use: { browserName },
  })),
});
