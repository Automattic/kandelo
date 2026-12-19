import type { WorkerErrorMessage } from "./worker-protocol";
import {
  classifyWasmCrashSignal,
  type HostProcessFailureCause,
  signalExitStatus,
} from "./trap-signals";

export type ThreadWorkerFailureDisposition =
  | {
    kind: "guest-fatal-trap";
    exitStatus: number;
    cause: HostProcessFailureCause;
  }
  | {
    kind: "host-thread-failure";
  };

/** Remove one worker generation and retire an empty per-process registry slot. */
export function removeThreadWorkerRegistryEntry<T>(
  registry: Map<number, T[]>,
  pid: number,
  entry: T,
): boolean {
  const entries = registry.get(pid);
  if (!entries) return false;
  const index = entries.indexOf(entry);
  if (index < 0) return false;
  entries.splice(index, 1);
  if (entries.length === 0) registry.delete(pid);
  return true;
}

export function threadWorkerFailureDisposition(
  reason: unknown,
  importFailureTrap?: WorkerErrorMessage["importFailureTrap"],
): ThreadWorkerFailureDisposition {
  const classification = classifyWasmCrashSignal(importFailureTrap ?? reason);
  if (classification === null) {
    return { kind: "host-thread-failure" };
  }
  return {
    kind: "guest-fatal-trap",
    exitStatus: signalExitStatus(classification.signum),
    cause: classification.cause,
  };
}
