import type { BrowserComputer } from "@host/owner/browser/computer";
import { formatErrorSummary } from "@host/shared/host-diagnostic";

export class UnconfirmedPersistentKernelQuiescence extends Error {
  constructor(readonly kernel: BrowserComputer, options?: ErrorOptions) {
    const detail = options?.cause === undefined ? "" : `: ${formatErrorSummary(options.cause)}`;
    super(`persistent kernel storage quiescence is unconfirmed; computer remains locked${detail}`, options);
  }
}

export class UnconfirmedPersistentBridgeQuiescence extends UnconfirmedPersistentKernelQuiescence {
  constructor(kernel: BrowserComputer, cause: unknown) {
    super(kernel, { cause });
    this.message = "persistent HTTP bridge ownership is uncertain; computer remains locked until reload";
  }
}

export async function withPersistentKernelCleanup<Result>(
  operation: () => Promise<Result>,
  cleanup: () => Promise<void>,
): Promise<Result> {
  let operationFailed = false;
  let operationError: unknown;
  try {
    return await operation();
  } catch (error) {
    operationFailed = true;
    operationError = error;
    throw error;
  } finally {
    try {
      await cleanup();
    } catch (cleanupError) {
      if (!operationFailed) throw cleanupError;
      const failures = new AggregateError(
        [operationError, cleanupError],
        `persistent kernel operation failed: ${formatErrorSummary(operationError)}; cleanup failed: ${formatErrorSummary(cleanupError)}`,
      );
      if (cleanupError instanceof UnconfirmedPersistentKernelQuiescence) {
        throw new UnconfirmedPersistentKernelQuiescence(cleanupError.kernel, { cause: failures });
      }
      throw failures;
    }
  }
}
