/** The kernel's fork resume generator Worker on Node (`program/fork-resume-service.ts`). */
import { parentPort } from "node:worker_threads";
import type { ForkResumeServiceControl } from "../fork-resume-service.ts";
import { ForkResumeService } from "../fork-resume-service-worker.ts";

if (!parentPort) throw new Error("the fork resume generator entry requires a worker");
const service = new ForkResumeService();
parentPort.on("message", (message: ForkResumeServiceControl) => service.control(message));
