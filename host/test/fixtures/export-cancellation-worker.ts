import { parentPort, workerData } from "node:worker_threads";
import { closeSync, openSync, writeFileSync, writeSync } from "node:fs";
import { KernelDriver } from "../../src/kernel/driver";
import { NodePlatformIO } from "../../src/vfs/host-directories";
import { imageReadFromContainer } from "../../src/vfs/deferred-fetch";
import { configureRootfsOverlayFromImage } from "../../src/kernel/process-lifecycle";
import type { StagedRootfsImageStorage } from "../../src/vfs/staged-rootfs-image";
import { readComputerFile, writeComputerFile } from "../support/computer-requests";

const { image, kernelWasm, destination } = workerData as { image: Uint8Array; kernelWasm: ArrayBuffer; destination: string };
try {
  const worker = new KernelDriver({ kernelMaxPages: 1024 }, new NodePlatformIO());
  configureRootfsOverlayFromImage(worker, { nosuid: false, image: { length: image.length, read: imageReadFromContainer(image) } });
  await worker.init(kernelWasm);
  await writeComputerFile(worker, "/owned-snapshot-payload", new Uint8Array(1024 * 1024).fill(81));
  const baseline = worker.root.ioMemory().used;
  writeFileSync(destination, new Uint8Array(0));
  const descriptor = openSync(destination, "r");
  const refusing: StagedRootfsImageStorage = {
    writeAllAt: (offset, bytes) => { writeSync(descriptor, bytes, 0, bytes.length, offset); },
    readExactAt: () => { throw new Error("nothing was written"); },
    getSize: () => 0, setSize: () => {}, flush: () => {},
  };
  let code: string | undefined;
  try { worker.root.exportTo(refusing); }
  catch (error) { code = (error as { code?: string }).code; }
  finally { closeSync(descriptor); }
  const afterFailure = worker.root.ioMemory().used;
  await writeComputerFile(worker, "/after-export-error", new TextEncoder().encode("usable"));
  const visible = new TextDecoder().decode((await readComputerFile(worker, "/after-export-error")).data);
  const beforeSuccess = worker.root.ioMemory().used;
  const { length } = await worker.root.exportBytes(() => { throw new Error("needs no file"); });
  const afterSuccess = worker.root.ioMemory().used;
  parentPort!.postMessage({ code, baseline, afterFailure, beforeSuccess, afterSuccess, length, visible });
} catch (error) { parentPort!.postMessage({ unexpected: String(error) }); }
