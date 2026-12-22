// SPDX-License-Identifier: GPL-2.0-or-later

import { browserLinuxEngine } from "./browser-engine";
import { serveLinuxWorker } from "./serve-worker";
import { workerEventLoopTurns } from "../worker-event-loop-turns";
import type { LinuxWorkerInit } from "./worker-service";

// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] This Worker idles between
// commands, and serving one can take several messages.
workerEventLoopTurns();

self.addEventListener("message", ({ data }: MessageEvent<LinuxWorkerInit>) => {
  // The SDK needs its inline transport for host-owned devices. This
  // disposable worker owns the SDK and all guest address spaces.
  serveLinuxWorker(data, browserLinuxEngine(data.options.webSdkUrl, true));
}, { once: true });
