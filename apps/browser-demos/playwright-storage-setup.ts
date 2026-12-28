import { execFileSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { setTimeout } from "node:timers/promises";
import { join } from "node:path";
import { ownedBrowserStorageRoot, removeBrowserStorageRoot, removeNewWritableStreams,
  removeTreeBestEffort, runTemporaryDirectory, webkitBrowsersRunning, webkitTemporaryDirectory,
  writableStreamFiles } from "./playwright-storage";
import { setup as prepareSharedMemoryTool } from "../../host/test/shared-memory-tool-setup";

export default function setup() {
  execFileSync("python3", [fileURLToPath(new URL("../../scripts/build-program-baseline.py", import.meta.url))], { stdio: "inherit" });
  prepareSharedMemoryTool();
  return prepareBrowserStorage();
}

export function prepareBrowserStorage() {
  if (process.platform !== "darwin") return;
  const root = ownedBrowserStorageRoot();
  const temporary = webkitTemporaryDirectory();
  const baseline = temporary === undefined ? new Set<string>() : writableStreamFiles(temporary);
  return async () => {
    if (process.env.KANDELO_PLAYWRIGHT_KEEP_STORAGE === "1") {
      console.log(`[browser-storage] retained ${root}`);
      return;
    }
    try {
      const deadline = Date.now() + 5000;
      while (webkitBrowsersRunning() && Date.now() < deadline) await setTimeout(100);
      if (webkitBrowsersRunning()) {
        console.warn("[browser-storage] cleanup skipped: a Playwright WebKit browser is still running");
        return;
      }
      if (temporary !== undefined) {
        const removed = removeNewWritableStreams(temporary, baseline);
        console.log(`[browser-storage] removed ${removed.files} staging files (${removed.bytes} allocated bytes)`);
      }
      // Best effort per entry: what the OS refuses stays, everything else
      // goes, and the refusals are reported once.
      const refused = root === undefined ? [] : await removeBrowserStorageRoot(root);
      const run = runTemporaryDirectory(process.env, fileURLToPath(new URL("../..", import.meta.url)),
        reason => console.warn(`[browser-storage] the run's temporary directory was not cleaned: ${reason}`));
      if (run !== undefined) {
        for (const name of readdirSync(run)) refused.push(...removeTreeBestEffort(join(run, name)));
      }
      // The storage root sits inside the run's directory, so its refusals
      // come back twice.
      const unique = [...new Set(refused)];
      if (unique.length > 0) {
        console.warn(`[browser-storage] removed the run's temporary files except ${unique.length} the OS refused: ${unique.join(", ")}`);
      } else if (root !== undefined || run !== undefined) {
        console.log("[browser-storage] removed the run's temporary files");
      }
    } catch (error) {
      console.warn("[browser-storage] cleanup failed:", error);
    }
  };
}
