// SPDX-License-Identifier: GPL-2.0-or-later

import { parentPort } from "node:worker_threads";
import { nodeLinuxEngine } from "./linux/node-engine";
import { serveLinuxWorker } from "../../src/linux/serve-worker";
import type { LinuxWorkerInit } from "../../src/linux/worker-service";

if (!parentPort) throw new Error("The Linux service requires a worker");
parentPort.once("message", (init: LinuxWorkerInit) => serveLinuxWorker(init, nodeLinuxEngine));
