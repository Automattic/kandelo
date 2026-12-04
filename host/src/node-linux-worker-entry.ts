// SPDX-License-Identifier: GPL-2.0-or-later

import { parentPort } from "node:worker_threads";
import { createNodeLinuxEngine } from "./linux/node-engine";
import { serveLinuxWorker } from "./linux/serve-worker";
import type { LinuxWorkerInit } from "./linux/worker-service";

if (!parentPort) throw new Error("The Linux service requires a worker");
parentPort.once("message", (init: LinuxWorkerInit) => serveLinuxWorker(init, createNodeLinuxEngine(true)));
