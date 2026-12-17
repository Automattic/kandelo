// Runs skopeo-browser.spec.ts with the browser app's Playwright setup (its
// Vite server, quiet fixture and Chromium, Firefox and WebKit projects).
import base from "../../../../apps/browser-demos/playwright.config";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";

export default {
  ...base,
  testDir: dirname(fileURLToPath(import.meta.url)),
  testMatch: "skopeo-browser.spec.ts",
  workers: 1,
  projects: base.projects?.filter((project) => ["chromium", "firefox", "webkit"].includes(project.name ?? "")),
  webServer: {
    ...base.webServer,
    cwd: fileURLToPath(new URL("../../../../apps/browser-demos/", import.meta.url)),
  },
};
