import { installBrowserSetImmediatePolyfill } from "../../../../host/web/src/browser-immediate-polyfill";
import { CentralizedKernelWorker } from "../../../../host/src/kernel-worker";
import { configureRootfsOverlayFromImage } from "../../../../host/src/process-lifecycle";
import { StorageCloseLedger } from "../../../../host/src/storage-close-ledger";
import { opfsDiskDirectory } from "../../../../host/src/vfs/overlay-storage";
import { BrowserTimeProvider } from "../../../../host/src/vfs/time";
import { exerciseInspectionAdmission } from "../../../../host/test/fixtures/inspection-admission";
import { readMachineFile } from "../../../../host/test/support/machine-requests";

installBrowserSetImmediatePolyfill();

self.onmessage = async event => {
  const { source, kernelWasm, name, phase } = event.data;
  let image: FileSystemSyncAccessHandle | undefined;
  const storage = new StorageCloseLedger();
  const failures: string[] = [];
  const fatalErrors: string[] = [];
  let result: Record<string, unknown> = {};
  try {
    image = await source.createSyncAccessHandle();
    const input = image!;
    const worker = new CentralizedKernelWorker({ maxWorkers: 1, dataBufferSize: 65536,
      useSharedMemory: true, kernelMaxPages: 1024 }, new BrowserTimeProvider(),
    { onKernelFatal: error => fatalErrors.push(String(error)) });
    configureRootfsOverlayFromImage(worker, { imageLength: input.getSize(),
      nosuid: false, imageRead: (offset, output) => input.read(output, { at: offset }) });
    await worker.init(kernelWasm);
    await worker.openSavedComputer(opfsDiskDirectory(name, storage),
      { requireExisting: phase === "recover", report: () => {} });
    if (phase === "recover") {
      result = { marker: new TextDecoder().decode((await readMachineFile(worker, "/after-inspection-refusal")).data) };
    } else {
      result = await exerciseInspectionAdmission(worker);
    }
    worker.syncRootfsPersistence();
  } catch (error) { failures.push(String(error)); }
  finally {
    for (const close of [() => storage.closeAll(), () => image?.close()]) {
      try { close(); } catch (error) { failures.push(String(error)); }
    }
  }
  self.postMessage({ ...result, fatalErrors, failures, closed: failures.length === 0 });
};
