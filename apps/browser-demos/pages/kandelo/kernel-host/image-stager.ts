import ImageStagerWorker from "./image-stager-worker.ts?worker";
import { ERRNO } from "../../../../../host/src/generated/abi";
import { referenceOpfsFile } from "../../../../../host/src/vfs/opfs-file-reference";
import type { ImageStagerRequest, ImageStagerResponse } from "./image-stager-protocol";

export const MAX_STAGER_MODULE_BYTES = 16 * 1024 * 1024;

export interface ImageStagerOptions {
  signal?: AbortSignal;
  assertCurrent?: () => void;
}

export class UnprovenStagingError extends Error {
  readonly retainTarget = true;
  constructor(cause: unknown) {
    super("Image staging worker cleanup is unproven; retain its staged target", { cause });
    this.name = "UnprovenStagingError";
  }
}

type Result = Extract<ImageStagerResponse, { type: "staged" }>;
type Job = Extract<ImageStagerRequest, { type: "stage" }>;

function snapshotModule(bytes: Uint8Array): Uint8Array {
  const length = bytes instanceof Uint8Array ? bytes.byteLength : 0;
  if (length === 0) {
    throw new Error("Image module bytes are invalid");
  }
  if (length > MAX_STAGER_MODULE_BYTES) {
    throw Object.assign(new Error("Image module exceeds its memory bound"), { code: "ENOMEM", errno: ERRNO.ENOMEM });
  }
  return new Uint8Array(new Uint8Array(bytes.buffer, bytes.byteOffset, length));
}

function runStager(job: Job, chunks: AsyncIterable<Uint8Array>,
  options: ImageStagerOptions): Promise<Result> {
  options.signal?.throwIfAborted();
  options.assertCurrent?.();
  const worker = new ImageStagerWorker();
  return new Promise<Result>((resolve, reject) => {
    let settled = false;
    let cancelling = false;
    let cancellationReason: unknown;
    let cancellationTimer: ReturnType<typeof setTimeout> | undefined;
    let iterator: AsyncIterator<Uint8Array> | undefined;
    let sourceComplete = false;
    let pulling = false;
    let currentChunk: Uint8Array | undefined;
    let currentOffset = 0;

    const post = (message: ImageStagerRequest, transfer: Transferable[] = []): void => {
      worker.postMessage(message, transfer);
    };
    const finish = (result: Result | undefined, failure?: { error: unknown }): void => {
      if (settled) return;
      settled = true;
      if (cancellationTimer !== undefined) clearTimeout(cancellationTimer);
      options.signal?.removeEventListener("abort", abort);
      worker.onmessage = null;
      worker.onerror = null;
      worker.onmessageerror = null;
      worker.terminate();
      const retainTarget = failure?.error instanceof UnprovenStagingError;
      if (iterator !== undefined && !sourceComplete) {
        try {
          const cleanup = iterator.return?.();
          if (cleanup !== undefined) void Promise.resolve(cleanup).catch(error => {
            console.warn("Image input cleanup failed", error);
          });
        } catch (error) {
          failure = { error: new AggregateError(failure === undefined ? [error] : [failure.error, error], "Image input cleanup failed") };
        }
      }
      currentChunk = undefined;
      if (retainTarget && failure !== undefined && !(failure.error instanceof UnprovenStagingError)) {
        failure = { error: new UnprovenStagingError(failure.error) };
      }
      if (failure !== undefined) reject(failure.error);
      else if (result !== undefined) resolve(result);
      else reject(new Error("Image staging worker produced no result"));
    };
    const cancel = (reason: unknown): void => {
      if (settled || cancelling) return;
      cancelling = true;
      cancellationReason = reason;
      cancellationTimer = setTimeout(() => {
        finish(undefined, { error: new UnprovenStagingError(cancellationReason) });
      }, 5000);
      try { post({ type: "cancel", message: String(reason) }); }
      catch (error) { finish(undefined, { error: new UnprovenStagingError(error) }); }
    };
    const abort = (): void => cancel(options.signal?.reason ?? new DOMException("Image operation aborted", "AbortError"));
    const current = (): void => {
      options.signal?.throwIfAborted();
      options.assertCurrent?.();
    };
    const pull = async (): Promise<void> => {
      if (pulling || sourceComplete) throw new Error("Unexpected image input request");
      pulling = true;
      try {
        current();
        iterator ??= chunks[Symbol.asyncIterator]();
        if (currentChunk === undefined || currentOffset === currentChunk.length) {
          currentChunk = undefined;
          currentOffset = 0;
          const next = await iterator.next();
          if (settled || cancelling) return;
          current();
          if (next.done) {
            sourceComplete = true;
            currentChunk = undefined;
            post({ type: "input", bytes: null });
            return;
          }
          const length = next.value instanceof Uint8Array ? next.value.byteLength : 0;
          if (length === 0 || length > 1024 * 1024) {
            throw new Error("Image input must use nonempty chunks of at most 1 MiB");
          }
          currentChunk = new Uint8Array(new Uint8Array(next.value.buffer, next.value.byteOffset, length));
          currentOffset = 0;
        }
        const bytes = currentChunk.slice(currentOffset, currentOffset + 65536);
        currentOffset += bytes.length;
        current();
        if (settled || cancelling) return;
        post({ type: "input", bytes }, [bytes.buffer as ArrayBuffer]);
      } finally { pulling = false; }
    };
    worker.onmessage = ({ data }: MessageEvent<ImageStagerResponse>) => {
      if (settled) return;
      if (data.type !== "input-needed") {
        let failure: { error: unknown } | undefined;
        try { current(); }
        catch (error) { failure = { error }; }
        if (cancelling) failure = { error: cancellationReason };
        if (data.type === "error" && failure === undefined) {
          const error = new Error(data.message) as Error & { errno?: number };
          if (Number.isInteger(data.errno) && data.errno! > 0 && data.errno! < 4096) error.errno = data.errno;
          failure = { error };
        }
        if (data.type === "staged" && !sourceComplete && failure === undefined) {
          failure = { error: new Error("Source staging worker completed before consuming the input stream") };
        }
        if (!data.closed) {
          finish(undefined, { error: new UnprovenStagingError(failure?.error) });
        } else if (failure !== undefined) finish(undefined, failure);
        else finish(data as Result);
        return;
      }
      if (cancelling) return;
      void pull().catch(cancel);
    };
    worker.onerror = event => {
      finish(undefined, { error: new UnprovenStagingError(new Error(event.message)) });
    };
    worker.onmessageerror = () => {
      finish(undefined, { error: new UnprovenStagingError(new Error("Image staging worker sent an uncloneable message")) });
    };
    options.signal?.addEventListener("abort", abort, { once: true });
    try {
      current();
      post(job, [job.moduleBytes.buffer as ArrayBuffer]);
    } catch (error) {
      finish(undefined, { error });
    }
  });
}

export async function stageSourceImageFile(
  file: FileSystemFileHandle,
  moduleBytes: Uint8Array,
  maximumLength: number,
  chunks: AsyncIterable<Uint8Array>,
  options: ImageStagerOptions = {},
): Promise<{ length: number; imageSha256: string }> {
  if (!Number.isSafeInteger(maximumLength) || maximumLength <= 0) throw new Error("Source staging bound is invalid");
  const copy = snapshotModule(moduleBytes);
  const result = await runStager({ type: "stage", file: await referenceOpfsFile(file), moduleBytes: copy, maximumLength }, chunks, options);
  if (!Number.isSafeInteger(result.length) || result.length <= 0
    || result.length > maximumLength || !/^[0-9a-f]{64}$/.test(result.imageSha256)) {
    throw new Error("Source staging worker returned an invalid identity");
  }
  return { length: result.length, imageSha256: result.imageSha256 };
}
