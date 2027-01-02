/** The kernel's fork resume generator Worker in a browser (`program/fork-resume-service.ts`). */
import type { ForkResumeServiceControl } from "../fork-resume-service";
import { ForkResumeService } from "../fork-resume-service-worker";
import { workerEventLoopTurns } from "../worker-event-loop-turns";

// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] This Worker idles
// between forks from new places, and each of those sends it two messages: a
// head start while the child is made, and the request that the program waits on.
const turns = workerEventLoopTurns();

const service = new ForkResumeService();
self.addEventListener("message", ({ data }: MessageEvent<ForkResumeServiceControl>) => {
  if (data.type === "connect") turns.noteMessagesFrom(data.port);
  service.control(data);
});
