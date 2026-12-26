/**
 * Main-thread side of VFS image composition.
 *
 * Spawns a composer worker, forwards its progress, and always terminates it —
 * on success, on failure, and on supersession. Termination is not tidiness:
 * on WebKit it is the only way the staging `SharedArrayBuffer` is reclaimed
 * deterministically, so a composer that outlives its boot is the exact leak
 * this worker exists to prevent.
 */

import ComposerWorker from "./image-composer-worker.ts?worker";
import type { ComposeImageJob, ComposeImageResult } from "./image-composer";
import type {
  ComposerToMainMessage,
  MainToComposerMessage,
} from "./image-composer-protocol";

export interface ComposeInWorkerOptions {
  onTick: (message: string) => void;
  /**
   * Returns false once a newer boot owns the session. Checked when the worker
   * reports progress and again on completion; a superseded composition is
   * abandoned by terminating the worker.
   */
  isCurrent: () => boolean;
  /** Thrown when `isCurrent()` goes false, so callers keep their own type. */
  supersededError: () => Error;
}

/**
 * Compose `job` in a disposable worker and return its serialized image.
 *
 * The returned bytes were transferred, not copied — this realm is only a
 * courier between the composer and the kernel worker.
 */
export function composeImageInWorker(
  job: ComposeImageJob,
  options: ComposeInWorkerOptions,
): Promise<ComposeImageResult> {
  const worker = new ComposerWorker();
  return new Promise<ComposeImageResult>((resolve, reject) => {
    const finish = (settle: () => void) => {
      worker.onmessage = null;
      worker.onerror = null;
      worker.onmessageerror = null;
      worker.terminate();
      settle();
    };
    const fail = (error: unknown) => finish(() => reject(error));
    const receive = (data: ComposerToMainMessage) => {
      if (data.type === "error") {
        const error = new Error(data.message);
        if (Number.isInteger(data.errno) && data.errno! > 0 && data.errno! < 4096) Object.assign(error, { errno: data.errno });
        if (data.stack) error.stack = data.stack;
        fail(error);
      } else if (!options.isCurrent()) {
        fail(options.supersededError());
      } else if (data.type === "tick") {
        options.onTick(data.message);
      } else {
        const { type: _type, ...result } = data;
        finish(() => resolve(result));
      }
    };
    worker.onmessage = ({ data }: MessageEvent<ComposerToMainMessage>) => {
      try { receive(data); } catch (error) { fail(error); }
    };
    worker.onerror = (event: ErrorEvent) => {
      fail(new Error(`image composer worker error: ${event.message}`));
    };
    worker.onmessageerror = () => {
      fail(new Error("image composer worker sent an uncloneable message"));
    };
    const message: MainToComposerMessage = { job };
    // Transfer the fetched image rather than copying it. The caller has
    // already read everything it needs from these bytes.
    try { worker.postMessage(message, [job.imageBytes.buffer as ArrayBuffer]); }
    catch (error) { fail(error); }
  });
}
