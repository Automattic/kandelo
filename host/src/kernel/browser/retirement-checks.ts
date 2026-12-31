/**
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
 * Start the kernel's retirement checks rewriter Worker: a module Worker
 * started from the kernel worker, as `kernel/browser/fork-resume-service.ts` starts
 * its own.
 */
import workerUrl from "../../program/browser/retirement-checks-worker.ts?worker&url";
import type { RetirementChecksReply, RetirementChecksWorker } from "../retirement-checks-service";

export function createBrowserRetirementChecksWorker(): RetirementChecksWorker {
  const worker = new Worker(workerUrl, { type: "module" });
  return {
    postMessage: (message) => worker.postMessage(message),
    onMessage: (received) => {
      worker.addEventListener("message", (event: MessageEvent<RetirementChecksReply>) => received(event.data));
    },
    onFailure: (failed) => {
      worker.addEventListener("error", (event) => {
        event.preventDefault(); // It ends this helper, not the kernel's Worker.
        failed(event.message || "error");
      });
      worker.addEventListener("messageerror", () => failed("a message could not be read"));
    },
    terminate: () => worker.terminate(),
  };
}
