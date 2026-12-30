import { KernelReentrantEntryError } from "./entry-gate";

export type KernelEntryRetryScheduler = (retry: () => void) => void;

// WHY not a timer: on Node.js one of 0 ms takes over a millisecond.
const scheduleOnLaterHostTurn: KernelEntryRetryScheduler = (retry) => {
  setImmediate(retry);
};

/**
 * Retry an immediate, result-bearing kernel entry after temporary contention.
 *
 * Result-bearing entries reject before retaining inputs or mutating kernel
 * state when another export owns the gate. Process-launch continuations have
 * already yielded to the host event loop, so unrelated HTTP, inspector, or
 * process activity may legitimately own that gate when they resume. Yielding
 * to a later host turn preserves serialization without translating contention
 * into a guest-visible fork, spawn, exec, or clone failure.
 */
export function retryKernelEntryResult<T>(
  operation: () => T,
  scheduleRetry: KernelEntryRetryScheduler = scheduleOnLaterHostTurn,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const attempt = (): void => {
      try {
        resolve(operation());
      } catch (error) {
        if (!(error instanceof KernelReentrantEntryError)) {
          reject(error);
          return;
        }
        try {
          scheduleRetry(attempt);
        } catch (scheduleError) {
          reject(scheduleError);
        }
      }
    };
    attempt();
  });
}
