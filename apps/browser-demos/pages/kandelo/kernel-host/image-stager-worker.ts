import { KandeloImageFs } from "../../../../../images/vfs/lib/kandelo-image-fs";
import { OpfsOverlayStorageFile } from "../../../../../host/src/vfs/overlay-storage";
import { ERRNO } from "../../../../../host/src/generated/abi";
import { openOpfsFileReference } from "../../../../../host/src/vfs/opfs-file-reference";
import { StorageCloseLedger } from "../../../../../host/src/kernel/storage-close-ledger";
import { createStorageHasher } from "../../../../../host/src/vfs/storage-hasher";
import type { ImageStagerRequest, ImageStagerResponse } from "./image-stager-protocol";

const controller = new AbortController();
let started = false;
let finished = false;
let receiveInput: ((bytes: Uint8Array | null) => void) | undefined;

function post(message: ImageStagerResponse): void {
  (self as unknown as Worker).postMessage(message);
}

function cancel(message: string): void {
  controller.abort(new DOMException(message, "AbortError"));
  const input = receiveInput;
  receiveInput = undefined;
  input?.(null);
}

async function* inputChunks(): AsyncGenerator<Uint8Array> {
  for (;;) {
    controller.signal.throwIfAborted();
    const pending = new Promise<Uint8Array | null>(resolve => { receiveInput = resolve; });
    post({ type: "input-needed" });
    const bytes = await pending;
    controller.signal.throwIfAborted();
    if (bytes === null) return;
    const length = bytes instanceof Uint8Array ? bytes.byteLength : 0;
    if (length === 0 || length > 65536 || !(bytes.buffer instanceof ArrayBuffer)) {
      throw new Error("Image staging worker received an invalid input window");
    }
    yield new Uint8Array(bytes.buffer, bytes.byteOffset, length);
  }
}

function errnoFor(error: unknown, depth = 0): number | undefined {
  const native = (error as { errno?: unknown } | null)?.errno;
  if (typeof native === "number" && Number.isInteger(native) && native > 0 && native < 4096) return native;
  const code = (error as { code?: unknown } | null)?.code;
  if (typeof code === "string" && Object.hasOwn(ERRNO, code)) return (ERRNO as Record<string, number>)[code];
  if ((error as { name?: unknown } | null)?.name === "QuotaExceededError") return ERRNO.ENOSPC;
  if (depth < 8 && error instanceof AggregateError && Array.isArray(error.errors) && error.errors.length === 1) {
    return errnoFor(error.errors[0], depth + 1);
  }
  return undefined;
}

async function run(job: Extract<ImageStagerRequest, { type: "stage" }>): Promise<void> {
  let target: OpfsOverlayStorageFile | undefined;
  const storage = new StorageCloseLedger();
  let closed = false;
  let reply: ImageStagerResponse;
  try {
    controller.signal.throwIfAborted();
    if (!Number.isSafeInteger(job.maximumLength) || job.maximumLength <= 0) throw new Error("Source staging bound is invalid");
    const filesystem = KandeloImageFs.createPositioned(job.moduleBytes);
    const hasher = createStorageHasher((operation, bytes) => filesystem.imagePolicyCall(operation, bytes));
    target = await storage.run(async () => OpfsOverlayStorageFile.openHandle(await openOpfsFileReference(job.file), storage));
    controller.signal.throwIfAborted();
    target.truncate(0);
    let length = 0;
    for await (const bytes of inputChunks()) {
      if (bytes.length > job.maximumLength - length) throw new Error("Source image exceeds its staged byte bound");
      hasher.update(bytes);
      target.writeAllAt(length, bytes);
      length += bytes.length;
    }
    if (length === 0) throw new Error("Source image is empty");
    target.truncate(length);
    target.flush();
    controller.signal.throwIfAborted();
    const imageSha256 = Array.from(hasher.finish(), byte => byte.toString(16).padStart(2, "0")).join("");
    reply = { type: "staged", length, imageSha256, closed: true };
  } catch (error) {
    reply = { type: "error", message: String(error), errno: errnoFor(error), closed: false };
  }
  try {
    await storage.beginRetirement();
    storage.closeAll();
    closed = true;
  } catch (error) {
    reply = { type: "error", message: `${reply.type === "error" ? `${reply.message}; ` : ""}Image file handle close failed: ${error}`,
      errno: (reply.type === "error" ? reply.errno : undefined) ?? errnoFor(error), closed: false };
    closed = false;
  }
  finished = true;
  if (reply.type === "error") post({ ...reply, closed });
  else if (!closed) post({ type: "error", message: "Image file handle closure is unproven", closed: false });
  else post(reply);
}

self.onmessage = ({ data }: MessageEvent<ImageStagerRequest>) => {
  if (finished) return;
  if (data.type === "cancel") { cancel(data.message); return; }
  if (data.type === "input") {
    const receiver = receiveInput;
    receiveInput = undefined;
    if (receiver === undefined) cancel("Unexpected image input");
    else receiver(data.bytes);
    return;
  }
  if (started) { cancel("Image staging worker received a second job"); return; }
  started = true;
  void run(data).catch(error => {
    finished = true;
    post({ type: "error", message: `Image staging worker failed: ${error}`, closed: false });
  });
};
