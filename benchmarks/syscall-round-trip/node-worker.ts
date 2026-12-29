import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { parentPort, workerData } from "node:worker_threads";
import { NodePlatformIO } from "../../host/node/src/vfs/host-directories";
import { NodeWorkerAdapter } from "../../host/node/src/worker-adapter-node";
import { runSdkExecution } from "../../host/test/fixtures/grouped-sdk-execution";

const { grouped, kernelPath, imageModulePath, ordinaryPath, programPath, processEntry, batchSize } = workerData;
const read = (path: string) => new Uint8Array(readFileSync(path)).buffer;
const result = await runSdkExecution({
  grouped,
  kernelBytes: read(kernelPath), imageModuleBytes: read(imageModulePath),
  ordinaryBytes: read(ordinaryPath), programBytes: read(programPath),
  joinOnExit: true, io: new NodePlatformIO(),
  adapter: new NodeWorkerAdapter(processEntry ? pathToFileURL(processEntry) : undefined),
  relistenBatchSize: batchSize,
});
parentPort!.postMessage({ ...result, phaseRows: (globalThis as { phaseRows?: unknown }).phaseRows });
parentPort!.close();
