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
