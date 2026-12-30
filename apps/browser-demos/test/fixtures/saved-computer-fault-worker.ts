/**
 * The kernel's worker, with browser storage that fails as the address asks:
 * `name` is the computer, `fault` what goes wrong.
 *
 * - `write`, `partial`, `flush`: the next change to the disk after a program
 *   starts, as when the site's storage is full.
 * - `disk`, `image`: every read of one file of the disk, or of the image it is made from.
 * - `snapshot`: an export's file opens only when the kernel is told to stop.
 * - `destroy`: the page's request to stop is lost.
 *
 * `close=refuse` refuses to close the file that failed.
 */
import { StorageCloseLedger } from "../../../../host/src/kernel/storage-close-ledger";

const queued: MessageEvent[] = [];
self.onmessage = event => queued.push(event);

const parameters = new URL(self.location.href).searchParams;
const name = parameters.get("name")!;
const fault = parameters.get("fault")!;
const refuseClose = parameters.get("close") === "refuse";

const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
const probeName = `fault-probe-${crypto.randomUUID()}`;
const probe = await directory.getFileHandle(probeName, { create: true });
const probeAccess = await probe.createSyncAccessHandle();
const files = Object.getPrototypeOf(probe) as FileSystemFileHandle;
const access = Object.getPrototypeOf(probeAccess) as FileSystemSyncAccessHandle;
probeAccess.close();
await directory.removeEntry(probeName);

const native = { create: files.createSyncAccessHandle, read: access.read, write: access.write, flush: access.flush, close: access.close };
const names = new WeakMap<FileSystemSyncAccessHandle, string>();
const isDisk = (file: string | undefined) => file !== undefined && /\.(?:g\d+\.volume|activation[01])/.test(file);
let armed = fault === "disk" || fault === "image";
let failed: FileSystemSyncAccessHandle | undefined;
let releaseSnapshot: (() => void) | undefined;

const report = (event: string, file: string) => self.postMessage({
  type: "host_diagnostic", pid: 0, source: "storage fault", message: JSON.stringify({ event, file }),
});
/** Whether this use of a file is the one that fails. */
const strikes = (handle: FileSystemSyncAccessHandle, on: string[], matches: (file: string | undefined) => boolean) => {
  if (!armed || failed !== undefined || !on.includes(fault) || !matches(names.get(handle))) return false;
  failed = handle;
  report("failed", names.get(handle)!);
  return true;
};
const full = () => new DOMException("injected quota exhaustion", "QuotaExceededError");

const retire = StorageCloseLedger.prototype.beginRetirement;
StorageCloseLedger.prototype.beginRetirement = function () {
  const drained = retire.call(this);
  releaseSnapshot?.();
  releaseSnapshot = undefined;
  return drained;
};
files.createSyncAccessHandle = async function (...options: Parameters<typeof native.create>) {
  const handle = await native.create.apply(this, options);
  if (this.name.startsWith(`${name}.`)) {
    names.set(handle, this.name);
    report("opened", this.name);
  }
  if (fault === "snapshot" && this.name === `${name}.snapshot`) {
    failed = handle;
    const released = new Promise<void>(resolve => { releaseSnapshot = resolve; });
    report("held", this.name);
    await released;
  }
  return handle;
};
access.read = function (...options: Parameters<typeof native.read>) {
  if (this === failed && (fault === "disk" || fault === "image") || strikes(this, ["disk"], isDisk) || strikes(this, ["image"], file => file === `${name}.base`)) {
    throw new DOMException("injected read failure", "UnknownError");
  }
  return native.read.apply(this, options);
};
access.write = function (source, options) {
  if (strikes(this, ["write", "partial"], isDisk)) {
    if (fault === "partial") {
      const bytes = ArrayBuffer.isView(source) ? new Uint8Array(source.buffer, source.byteOffset, source.byteLength) : new Uint8Array(source);
      native.write.call(this, bytes.subarray(0, Math.floor(bytes.length / 2)), options);
    }
    throw full();
  }
  return native.write.call(this, source, options);
};
access.flush = function () {
  if (strikes(this, ["flush"], isDisk)) throw full();
  return native.flush.call(this);
};
access.close = function () {
  const file = names.get(this);
  if (refuseClose && this === failed) {
    report("close refused", file!);
    throw new DOMException("injected close failure", "UnknownError");
  }
  native.close.call(this);
  if (file !== undefined) report("closed", file);
  names.delete(this);
};

await import("../../../../host/src/kernel/browser/kernel-worker");
const handle = self.onmessage!;
self.onmessage = event => {
  if (event.data?.type === "run_program") armed = true;
  if (fault === "destroy" && event.data?.type === "destroy") return;
  handle.call(self, event);
};
for (const event of queued) self.onmessage.call(self, event);
