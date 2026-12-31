/**
 * Start the kernel's fork resume generator Worker in a browser: a module
 * Worker running `fork-resume-service-worker-browser`, started from the
 * kernel worker, as `kgpu/browser/start.ts` starts its GPU worker.
 */
import serviceWorkerUrl from "../../program/browser/fork-resume-service-worker.ts?worker&url";
import type { ForkResumeServiceWorker } from "../../program/fork-resume-service";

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
