import { execFileSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { setTimeout } from "node:timers/promises";
import { basename, dirname, join } from "node:path";
import { ownedBrowserStorageRoot, removeBrowserStorageRoot, removeNewWritableStreams,
  removeTreeBestEffort, webkitBrowsersRunning, webkitTemporaryDirectory, writableStreamFiles } from "./playwright-storage";

/** This run's own temporary directory, when tests/playwright-run.ts made one:
 *  `.scratch/validation-scratch/<run id>/tmp`. Everything in it is the run's
 *  (browser profiles, the Vite source-only and public copies, compile
 *  caches). Anything else is left alone. */
function runTemporaryDirectory(): string | undefined {
  const temporary = process.env.TMPDIR?.replace(/\/+$/, "");
  const id = process.env.KANDELO_PLAYWRIGHT_RUN_ID;
  if (temporary === undefined || id === undefined || basename(temporary) !== "tmp") return undefined;
  const run = dirname(temporary);
  if (basename(run) !== id || basename(dirname(run)) !== "validation-scratch") return undefined;
  return temporary;
}

export default function setup() {
  execFileSync("python3", [fileURLToPath(new URL("../../scripts/build-program-baseline.py", import.meta.url))], { stdio: "inherit" });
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
      const run = runTemporaryDirectory();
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
