import { parentPort, workerData } from "node:worker_threads";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/vfs/host-directories";
import { imageReadFromContainer } from "../../src/vfs/deferred-fetch";
import { configureRootfsOverlayFromImage } from "../../src/process-lifecycle";
import { nodeDiskDirectory } from "../../src/vfs/node-overlay-storage";

const { image, kernelWasm, path } = workerData as { image: Uint8Array; kernelWasm: ArrayBuffer; path: string };
const worker = new CentralizedKernelWorker(
  { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, kernelMaxPages: 1024 }, new NodePlatformIO(),
);
configureRootfsOverlayFromImage(worker, {
  imageLength: image.byteLength, imageRead: imageReadFromContainer(image), nosuid: false,
});
await worker.init(kernelWasm, true);
await worker.openSavedComputer(nodeDiskDirectory(path), { resizable: true, requireExisting: true, report: () => {} });
const visible = new TextDecoder().decode(worker.rootfsReadFile("/state"));
worker.syncRootfsPersistence();
parentPort!.postMessage({ visible, memory: worker.rootfsJournalStateMemory(), ioMemory: worker.rootfsIoMemory() });
