/**
 * Start the kernel's fork resume generator Worker in a browser: a module
 * Worker running `fork-resume-service-worker-browser`, started from the
 * kernel worker, as `kgpu/browser/start.ts` starts its GPU worker.
 */
import serviceWorkerUrl from "../../program/browser/fork-resume-service-worker.ts?worker&url";
import type { ForkResumeServiceWorker } from "../../program/fork-resume-service";

/**
 * Fetch the Worker's script, so that the browser's HTTP cache has it. The
 * Worker itself starts at the computer's first fork. Resolves when the script
 * is there or cannot be had; the first fork then loads it, or says why not.
 *
 * WHY: a page that has lost the network still starts programs, whose script
 * came with the computer. Its first fork must not be the one thing that needs
 * the network. WHY the page does it: the kernel's Worker runs its code only
 * late in the start, which would then wait for one more round trip. The bytes
 * are not kept in a blob: WebKit's automation can refuse a new blob Worker
 * offline (docs/persistent-program-compatibility.md).
 */
export async function fetchBrowserForkResumeServiceScript(): Promise<void> {
  try {
    await (await fetch(serviceWorkerUrl)).arrayBuffer();
  } catch {
    // Nothing is lost yet: this computer may never fork.
  }
}

export function createBrowserForkResumeServiceWorker(): ForkResumeServiceWorker {
  // Module Workers, like every Kandelo Worker (see BrowserWorkerAdapter).
  const worker = new Worker(serviceWorkerUrl, { type: "module" });
  return {
    postMessage: (message, transfer) => worker.postMessage(message, transfer ?? []),
    onFailure: (failed) => {
      let reported = false;
      const report = (reason: string) => {
        if (reported) return;
        reported = true;
        failed(reason);
      };
      worker.addEventListener("error", (event) => {
        event.preventDefault(); // It ends this helper, not the kernel's Worker.
        report(event.message || "error");
      });
      worker.addEventListener("messageerror", () => report("a message could not be read"));
    },
    terminate: () => worker.terminate(),
  };
}
