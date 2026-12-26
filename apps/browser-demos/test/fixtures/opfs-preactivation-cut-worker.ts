import { installBrowserSetImmediatePolyfill } from "../../../../host/src/browser-immediate-polyfill";
import { acquireBrowserPersistenceJournalLease } from "../../../../host/src/browser-persistence-journal-lease";
import { CentralizedKernelWorker } from "../../../../host/src/kernel-worker";
import { configureRootfsOverlayFromImage } from "../../../../host/src/process-lifecycle";
import type { DiskDirectory } from "../../../../host/src/vfs/disk-files";
import { opfsDiskDirectory, type PersistentOverlayStorage } from "../../../../host/src/vfs/overlay-storage";
import { BrowserTimeProvider } from "../../../../host/src/vfs/time";

installBrowserSetImmediatePolyfill();

self.onmessage = async ({ data }: MessageEvent<{
  name: string; kernelWasm: ArrayBuffer; base: FileSystemFileHandle; interrupt: boolean;
}>) => {
  const { name, kernelWasm, base, interrupt } = data;
  try {
    const worker = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, kernelMaxPages: 1024 },
      new BrowserTimeProvider(),
    );
    const release = await acquireBrowserPersistenceJournalLease(name);
    const image = await base.createSyncAccessHandle();
    configureRootfsOverlayFromImage(worker, {
      imageLength: image.getSize(), imageRead: (offset, bytes) => image.read(bytes, { at: offset }),
      nosuid: false,
    });
    await worker.init(kernelWasm, true);
    const reclaimed: string[] = [];
    let sealed = false;
    const open = new Set<PersistentOverlayStorage>();
    const disk = opfsDiskDirectory(name);
    const directory: DiskDirectory = {
      ...disk,
      async open(file, create) {
        const storage = await disk.open(file, create);
        if (storage === null) return null;
        open.add(storage);
        return {
          len: () => storage.len(),
          readExactAt: (offset, bytes) => storage.readExactAt(offset, bytes),
          writeAllAt(offset, bytes) {
            if (interrupt && sealed && file.startsWith("activation")) {
              // The kernel has flushed and verified all three target files.
              // Keep ownership live until the test terminates this worker.
              self.postMessage({ stage: "verified-before-activation", source: "legacy" });
              Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
              throw new Error("discarded storage owner resumed");
            }
            storage.writeAllAt(offset, bytes);
          },
          truncate(length) {
            if (Number(length) === 0 && storage.len() > 0 && file.startsWith("g")) reclaimed.push(file);
            storage.truncate(length);
          },
          flush() {
            storage.flush();
            sealed ||= file.endsWith(".seal") && storage.len() > 0;
          },
          close() { open.delete(storage); storage.close(); },
        };
      },
    };
    await worker.openSavedComputer(directory, { resizable: true, requireExisting: true, report: () => {} });
    await worker.compactSavedDisk();
    let target: string | undefined;
    for await (const file of disk.list()) if (file.endsWith(".seal")) target = file.split(".")[0];
    await worker.stopSavedDisk();
    for (const storage of open) storage.close();
    image.close();
    worker.disposeRootfsDeferredTransport();
    await release();
    self.postMessage({ stage: "activated", source: "legacy", target, reclaimed: reclaimed.sort() });
  } catch (error) { self.postMessage({ error: String(error) }); }
};
