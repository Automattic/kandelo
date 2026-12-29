import { parentPort, workerData } from "node:worker_threads";
import { closeSync, openSync, writeFileSync, writeSync } from "node:fs";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../node/src/vfs/host-directories";
import { configureRootfsOverlayFromImage } from "../../src/process-lifecycle";
import type { StagedRootfsImageStorage } from "../../src/vfs/staged-rootfs-image";
import { readMachineFile, writeMachineFile } from "../support/machine-requests";

const { image, kernelWasm, destination } = workerData as { image: Uint8Array; kernelWasm: ArrayBuffer; destination: string };
try {
  const worker = new CentralizedKernelWorker({ maxWorkers: 1, dataBufferSize: 65536,
    useSharedMemory: true, kernelMaxPages: 1024 }, new NodePlatformIO());
  configureRootfsOverlayFromImage(worker, { imageLength: image.length, nosuid: false,
    imageRead: (offset, output) => {
      const source = image.subarray(offset, offset + output.length);
      output.set(source);
      return source.length;
    } });
  await worker.init(kernelWasm);
  await writeMachineFile(worker, "/owned-snapshot-payload", new Uint8Array(1024 * 1024).fill(81));
  const baseline = worker.rootfsIoMemory().used;
  writeFileSync(destination, new Uint8Array(0));
  const descriptor = openSync(destination, "r");
  const refusing: StagedRootfsImageStorage = {
    writeAllAt: (offset, bytes) => { writeSync(descriptor, bytes, 0, bytes.length, offset); },
    readExactAt: () => { throw new Error("nothing was written"); },
    getSize: () => 0, setSize: () => {}, flush: () => {},
  };
  let code: string | undefined;
  try { worker.writeRootfsImageTo(refusing); }
  catch (error) { code = (error as { code?: string }).code; }
  finally { closeSync(descriptor); }
  const afterFailure = worker.rootfsIoMemory().used;
  await writeMachineFile(worker, "/after-export-error", new TextEncoder().encode("usable"));
  const visible = new TextDecoder().decode((await readMachineFile(worker, "/after-export-error")).data);
  const beforeSuccess = worker.rootfsIoMemory().used;
  const { length } = await worker.exportRootfsImageBytes(() => { throw new Error("needs no file"); });
  const afterSuccess = worker.rootfsIoMemory().used;
  parentPort!.postMessage({ code, baseline, afterFailure, beforeSuccess, afterSuccess, length, visible });
} catch (error) { parentPort!.postMessage({ unexpected: String(error) }); }
