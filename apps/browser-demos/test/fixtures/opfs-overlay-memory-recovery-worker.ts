import { installBrowserSetImmediatePolyfill } from "../../../../host/src/browser-immediate-polyfill";
import { CentralizedKernelWorker } from "../../../../host/src/kernel-worker";
import { configureRootfsOverlayFromImage } from "../../../../host/src/process-lifecycle";
import { opfsDiskDirectory } from "../../../../host/src/vfs/overlay-storage";
import { BrowserTimeProvider } from "../../../../host/src/vfs/time";

installBrowserSetImmediatePolyfill();

self.onmessage = async ({ data: { name, kernelWasm } }: MessageEvent<{ name: string; kernelWasm: ArrayBuffer }>) => {
  try {
    const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
    const image = await (await directory.getFileHandle(`${name}.base`)).createSyncAccessHandle();
    const worker = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, kernelMaxPages: 1024 },
      new BrowserTimeProvider(),
    );
    configureRootfsOverlayFromImage(worker, {
      imageLength: image.getSize(), imageRead: (offset, destination) => image.read(destination, { at: offset }),
      nosuid: false,
    });
    await worker.init(kernelWasm, true);
    // The test ends this Worker, which releases the files.
    await worker.openSavedComputer(opfsDiskDirectory(name), { resizable: true, requireExisting: true, report: () => {} });
    const visible = new TextDecoder().decode(worker.rootfsReadFile("/state"));
    worker.syncRootfsPersistence();
    self.postMessage({ visible, memory: worker.rootfsJournalStateMemory(), ioMemory: worker.rootfsIoMemory() });
  } catch (error) { self.postMessage({ error: String(error) }); }
};
