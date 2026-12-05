import { existsSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { parentPort, workerData } from "node:worker_threads";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/platform/node";
import { configureRootfsOverlayFromImage } from "../../src/process-lifecycle";
import { HostFileSystem } from "../../src/vfs/host-fs";
import { NodeImageReader } from "../../src/vfs/node-image-reader";
import { openNodeOverlayStorage } from "../../src/vfs/node-overlay-storage";
import { OverlayStorageFile } from "../../src/vfs/overlay-storage";
import { runUpgradeOwner, type StorageBoundary } from "./kifs-upgrade-cuts";
import { recordStorage, type StorageEvent } from "./kifs-power-loss";

const { directory, identity, kernelPath, action, traceStorage, forwardAcknowledgements, pauseBoundary, orderAddon } = workerData;
const image = NodeImageReader.open(join(directory, "base.img"), undefined, true);
const worker = new CentralizedKernelWorker(
  { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true, kernelMaxPages: 1024 }, new NodePlatformIO(),
);
try {
  configureRootfsOverlayFromImage(worker, {
    imageLength: image.length, imageRead: (offset, bytes) => {
      if (action === "reopen") throw new Error("active volume boot read its checked base");
      return image.readAt(offset, bytes);
    },
    persistentImageBinding: { identitySha256: identity, dataCachePages: 1, indexCachePages: 1 },
    foreignPrefixes: [], nosuid: false,
  });
  await worker.init(Uint8Array.from(readFileSync(kernelPath)).buffer, true);
  const backend = new HostFileSystem(directory);
  let orderNextFlush = false;
  if (orderAddon !== undefined) {
    if (process.platform !== "darwin" || action !== "publish-active-boundary" || !pauseBoundary) {
      throw new Error("Darwin ordering is only available for the active-volume cut trial");
    }
    const { order } = createRequire(import.meta.url)(orderAddon) as { order(fd: number): void };
    const sync = backend.fsync.bind(backend);
    backend.fsync = fd => {
      if (!orderNextFlush) return sync(fd);
      orderNextFlush = false;
      order(fd);
    };
  }
  const trace: StorageEvent[] = [];
  let occurrences = 0;
  const report = (result: unknown) => parentPort!.postMessage(result);
  const reportBoundary = (event: StorageBoundary) => {
    const held = event.phase === pauseBoundary.phase && ++occurrences === pauseBoundary.occurrence;
    const match = /^(payload|root-1|root-2)-flush\.(before|after)$/.exec(event.phase);
    // 2026-11-28: Select the storage primitive at the active flush edge.
    // Preparation, recovery, and the final flush keep the usual backend.
    const primitive = match && orderAddon !== undefined
      ? match[1] === "root-2" ? "node-fsync" : "darwin-order" : undefined;
    if (primitive === "darwin-order" && match?.[2] === "before") orderNextFlush = true;
    report({ storageBoundary: { ...event, primitive }, held });
    if (held) {
      // Freeze the owner while the independent controller records the trigger.
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
      throw new Error("paused storage owner resumed");
    }
  };
  const result = await runUpgradeOwner(worker, {
    activationCodec: worker.overlayActivationCodec(), sealCodec: worker.overlaySealCodec(),
    flushDirectory: process.platform === "linux" || process.platform === "darwin" ? () => {
      backend.flushRootDirectory();
      if (traceStorage) trace.push({ kind: "directory-flush" });
    } : undefined,
    listSlots: () => readdirSync(directory).flatMap(name => /^(g[0-9]+)\.(?:journal|index|seal)$/.exec(name)?.[1] ?? []),
    open: async (slot, kind, create) => {
      const name = `${slot}.${kind}`;
      const exists = existsSync(join(directory, name));
      if (!create && !exists) return null;
      const storage = orderAddon === undefined
        ? openNodeOverlayStorage(directory, name, create)
        : OverlayStorageFile.open(backend, `/${name}`, create, true);
      if (!traceStorage) return storage;
      if (!exists) trace.push({ kind: "create", file: name });
      return recordStorage(storage, name, trace);
    },
    remove: async (slot, kind) => {
      const name = `${slot}.${kind}`;
      const path = join(directory, name);
      const existed = traceStorage && existsSync(path);
      rmSync(path, { force: true });
      if (existed) trace.push({ kind: "remove", file: name });
    },
  }, action, report, traceStorage || pauseBoundary ? phase => {
    if (traceStorage) {
      trace.push({ kind: "ack", phase });
      if (forwardAcknowledgements) report({ acknowledgement: phase });
    }
    if (pauseBoundary) reportBoundary({ phase: `mounted-${phase}.after` });
  } : undefined, pauseBoundary ? reportBoundary : undefined);
  report(traceStorage ? { result, trace } : result);
} finally {
  worker.disposeRootfsDeferredTransport();
  image.close();
}
