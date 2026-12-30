// SPDX-License-Identifier: GPL-2.0-or-later

import { browserLinuxEngine } from "./browser-engine";
import { serveLinuxWorker } from "./serve-worker";
import { workerEventLoopTurns } from "../program/worker-event-loop-turns";
import type { LinuxWorkerInit } from "./worker-service";

// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] This Worker idles between
// commands, and serving one can take several messages.
workerEventLoopTurns();

self.addEventListener("message", ({ data }: MessageEvent<LinuxWorkerInit>) => {
  serveLinuxWorker(data, browserLinuxEngine(data.options.webSdkUrl));
}, { once: true });
