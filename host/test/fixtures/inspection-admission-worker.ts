import { closeSync, openSync, readSync, statSync } from "node:fs";
import { join } from "node:path";
import { parentPort, workerData } from "node:worker_threads";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../node/src/vfs/host-directories";
import { nodeDiskDirectory } from "../../node/src/vfs/node-overlay-storage";
import { configureRootfsOverlayFromImage } from "../../src/process-lifecycle";
import { StorageCloseLedger } from "../../src/storage-close-ledger";
import { exerciseInspectionAdmission } from "./inspection-admission";
import { readMachineFile } from "../support/machine-requests";

const { imagePath, kernelWasm, directory, phase } = workerData;
let descriptor: number | undefined;
const storage = new StorageCloseLedger();
let result: Record<string, unknown> = {};
const failures: string[] = [];
const fatalErrors: string[] = [];
try {
  const worker = new CentralizedKernelWorker({ maxWorkers: 1, dataBufferSize: 65536,
    useSharedMemory: true, kernelMaxPages: 1024 }, new NodePlatformIO(),
  { onKernelFatal: error => fatalErrors.push(String(error)) });
  descriptor = openSync(imagePath, "r");
  configureRootfsOverlayFromImage(worker, { imageLength: statSync(imagePath).size, nosuid: false,
    imageRead: (offset, output) => readSync(descriptor!, output, 0, output.length, offset) });
  await worker.init(kernelWasm);
  await worker.openSavedComputer(nodeDiskDirectory(join(directory, "computer"), storage),
    { requireExisting: phase === "recover", report: () => {} });
  result = phase === "exercise" ? await exerciseInspectionAdmission(worker)
    : { marker: new TextDecoder().decode((await readMachineFile(worker, "/after-inspection-refusal")).data) };
  worker.syncRootfsPersistence();
} catch (error) { failures.push(String(error)); }
finally {
  try { storage.closeAll(); } catch (error) { failures.push(String(error)); }
  try { if (descriptor !== undefined) closeSync(descriptor); } catch (error) { failures.push(String(error)); }
}
parentPort!.postMessage({ ...result, fatalErrors, failures });
