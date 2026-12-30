/** The kernel's fork resume generator Worker in a browser (`program/fork-resume-service.ts`). */
import type { ForkResumeServiceControl } from "../fork-resume-service";
import { ForkResumeService } from "../fork-resume-service-worker";

const service = new ForkResumeService();
self.addEventListener("message", (event: MessageEvent<ForkResumeServiceControl>) => service.control(event.data));
