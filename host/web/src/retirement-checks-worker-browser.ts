/** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] The kernel's retirement
 * checks rewriter Worker (`retirement-checks-service.ts`). */
import { RetirementChecksRewriter } from "../../src/retirement-checks";
import type { RetirementChecksReply, RetirementChecksRequest } from "../../src/retirement-checks-service";
import { workerEventLoopTurns } from "../../src/worker-event-loop-turns";

// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] This Worker idles
// between launches, and launches close together each send it a program.
workerEventLoopTurns();

let rewriter: RetirementChecksRewriter | undefined;

self.addEventListener("message", ({ data }: MessageEvent<RetirementChecksRequest>) => {
  if (data.type === "init") {
    rewriter = new RetirementChecksRewriter(data.rewriter);
    return;
  }
  let reply: RetirementChecksReply;
  try {
    if (rewriter === undefined) throw new Error("the rewriter Worker is not initialized");
    const result = rewriter.rewrite(new Uint8Array(data.program), data.base);
    reply = result.bytes
      ? { id: data.id, bytes: result.bytes.buffer, skippedFunctions: result.skippedFunctions }
      : { id: data.id };
  } catch (error) {
    reply = { id: data.id, error: error instanceof Error ? error.message : String(error) };
  }
  self.postMessage(reply, { transfer: reply.bytes ? [reply.bytes] : [] });
});
