/** The kernel's fork resume generator Worker in a browser (`fork-resume-service.ts`). */
import type { ForkResumeServiceControl } from "../../src/fork-resume-service";
import { ForkResumeService } from "../../src/fork-resume-service-worker";

const service = new ForkResumeService();
self.addEventListener("message", (event: MessageEvent<ForkResumeServiceControl>) => service.control(event.data));
