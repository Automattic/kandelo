import { installBrowserSetImmediatePolyfill } from "../../../../host/src/browser-immediate-polyfill";
import { CentralizedKernelWorker } from "../../../../host/src/kernel-worker";
import { CONSTRAINED_MEMORY_PROFILE } from "../../../../host/src/runtime-memory-profile";
import { OpfsOverlayStorageFile } from "../../../../host/src/vfs/overlay-storage";
import { BrowserTimeProvider } from "../../../../host/src/vfs/time";
import { VirtualPlatformIO } from "../../../../host/src/vfs/vfs";

installBrowserSetImmediatePolyfill();

self.onmessage = async (event: MessageEvent<{ image: ArrayBuffer; kernel: ArrayBuffer; identity: string }>) => {
  const { image, kernel, identity } = event.data;
  const root = await navigator.storage.getDirectory();
  const name = `kifs-journal-handoff-${crypto.randomUUID()}`;
  const handles = new Set<OpfsOverlayStorageFile>();
  let result: unknown;
  const failures: string[] = [];
  try {
    const directory = await root.getDirectoryHandle(name, { create: true });
    const open = async (file: string, create = true) => {
      const storage = await OpfsOverlayStorageFile.openHandle(await directory.getFileHandle(file, { create }));
      handles.add(storage);
      return storage;
    };
    const close = (storage: OpfsOverlayStorageFile) => {
      storage.close();
      handles.delete(storage);
    };
    const boot = async (checkpoint: OpfsOverlayStorageFile, log: OpfsOverlayStorageFile, id: string, initialize: boolean) => {
      const worker = new CentralizedKernelWorker(
        { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true,
          kernelMaxPages: CONSTRAINED_MEMORY_PROFILE.kernelMaxPages },
        new VirtualPlatformIO([], new BrowserTimeProvider()),
      );
      worker.configureKifsV3Root(checkpoint, id, false, { storage: log, initialize });
      await worker.init(kernel);
      return worker;
    };

    let checkpoint = await open("checkpoint-0");
    checkpoint.writeAllAt(0, new Uint8Array(image));
    checkpoint.flush();
    let log = await open("redo-0");
    const worker = await boot(checkpoint, log, identity, true);
    const selector = await open("selector");
    const contents = new Uint8Array(224 * 1024);
    const verifyContents = (mounted: CentralizedKernelWorker) => {
      const payload = mounted.rootfsReadFile("/home/handoff");
      if (payload.length !== contents.length || payload.some((byte, index) => byte !== contents[index])) {
        throw new Error("rotated journal recovered the wrong bytes");
      }
      return payload.length;
    };
    const handoffs = [];
    for (let generation = 1; generation <= 2; generation++) {
      const next = await open(`checkpoint-${generation}`);
      const nextLog = await open(`redo-${generation}`);
      let writes = 0;
      while (!worker.kifsCompactionNeeded() && writes < 16) {
        contents.fill(generation * 16 + writes++);
        worker.rootfsWriteFile("/home/handoff", contents, 0o640);
        worker.syncRootfsPersistence();
      }
      if (!worker.kifsCompactionNeeded()) throw new Error("did not request journal rotation");
      const journalBytesBefore = log.len();
      const start = performance.now();
      worker.rotateKifsJournal(next, nextLog, generation.toString(16).padStart(64, "0"), () => {
        selector.writeAllAt(0, Uint8Array.of(generation));
        selector.flush();
        return true;
      });
      const rotationMs = performance.now() - start;
      if (worker.kifsCompactionNeeded()) throw new Error("handoff did not reset journal pressure");
      verifyContents(worker);
      close(checkpoint);
      close(log);
      await directory.removeEntry(`checkpoint-${generation - 1}`);
      await directory.removeEntry(`redo-${generation - 1}`);
      checkpoint = next;
      log = nextLog;
      handoffs.push({ writes, journalBytesBefore, journalBytesAfter: log.len(), checkpointBytes: checkpoint.len(), rotationMs });
    }
    contents.fill(63);
    worker.rootfsWriteFile("/home/handoff", contents, 0o640);
    worker.syncRootfsPersistence();
    close(checkpoint);
    close(log);
    const selected = new Uint8Array(1);
    selector.readExactAt(0, selected);
    const [slot] = selected;
    if (slot !== 2) throw new Error("incorrect durable selection");
    const recovered = await boot(await open(`checkpoint-${slot}`, false), await open(`redo-${slot}`, false),
      slot.toString(16).padStart(64, "0"), false);
    result = { handoffs, recoveredBytes: verifyContents(recovered) };
  } catch (error) {
    failures.push(String(error));
  } finally {
    for (const handle of handles) {
      try { handle.close(); } catch (error) { failures.push(String(error)); }
    }
    try { await root.removeEntry(name, { recursive: true }); } catch (error) { failures.push(String(error)); }
  }
  self.postMessage(failures.length ? { error: failures.join(" | ") } : result);
};
