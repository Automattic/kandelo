/**
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
 * Start the kernel's retirement checks rewriter Worker: a module Worker
 * started from the kernel worker, as `fork-resume-service-browser.ts` starts
 * its own.
 */
import type { RetirementChecksReply, RetirementChecksWorker } from "../../src/retirement-checks-service";

export function createBrowserRetirementChecksWorker(): RetirementChecksWorker {
  const worker = new Worker(new URL("./retirement-checks-worker-browser.js", import.meta.url), { type: "module" });
  return {
    postMessage: (message) => worker.postMessage(message),
    onMessage: (received) => {
      worker.addEventListener("message", (event: MessageEvent<RetirementChecksReply>) => received(event.data));
    },
    onFailure: (failed) => {
      worker.addEventListener("error", (event) => failed(event.message || "error"));
      worker.addEventListener("messageerror", () => failed("a message could not be read"));
    },
    terminate: () => worker.terminate(),
  };
}
