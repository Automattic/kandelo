import type { ProcessLayout } from "../process-layout";
import type { ProcessMetadataEntry } from "../process-metadata-entry";

/**
 * The whole state of a frozen machine (docs/architecture.md, "Machine
 * freeze"): every guest thread has stored its call stack in its own memory,
 * so the memories below are all a host needs to run the machine again.
 */
export interface MachineCheckpoint {
  /** `CentralizedKernelWorker.checkpointKernelMemory`. */
  kernelMemory: Uint8Array;
  processes: ProcessCheckpoint[];
}

export interface ProcessCheckpoint {
  pid: number;
  /** The program the process runs; the kernel holds its argv and environment. */
  programBytes: ArrayBuffer;
  /** What the frozen host showed for the process in its diagnostics. */
  argv: ProcessMetadataEntry[];
  memory: Uint8Array;
  /** The layout the kernel gave the program. The kernel memory holds it too,
   * and refuses a channel that is not where it put one. */
  layout: ProcessLayout;
}
