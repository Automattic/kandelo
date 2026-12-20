/**
 * Start the kernel's fork resume generator Worker in a browser: a module
 * Worker running `fork-resume-service-worker-browser`, started from the
 * kernel worker, as `kgpu-browser.ts` starts its GPU worker.
 */
import serviceWorkerUrl from "./fork-resume-service-worker-browser.ts?worker&url";
import type { ForkResumeServiceWorker } from "./fork-resume-service";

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
      worker.addEventListener("error", (event) => report(event.message || "error"));
      worker.addEventListener("messageerror", () => report("a message could not be read"));
    },
    terminate: () => worker.terminate(),
  };
}
