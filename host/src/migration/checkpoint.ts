import type { ProcessLayout } from "../process-layout";
import type { KernelThreadSlot } from "../thread-slots";
import type { ProcessMetadataEntry } from "../process-metadata-entry";

/**
 * The whole state of a frozen machine (docs/architecture.md, "Machine
 * freeze"): every guest thread has stored its call stack in its own memory,
 * so the memories below are all a host needs to run the machine again.
 */
export interface MachineCheckpoint {
  /** `CentralizedKernelWorker.checkpointKernelMemory`. */
  kernelMemory: Uint8Array;
  hostInput: HostInputCheckpoint;
  processes: ProcessCheckpoint[];
  /** The memory of each memory group. It holds every process of the group. */
  groupMemories: GroupMemoryCheckpoint[];
  /**
   * What the GPU worker of the frozen host held and no memory above holds:
   * the contents of the GPU buffer objects and what makes each GL context
   * again, as bytes that only the GPU executor reads (`KgpuHost.snapshot`).
   * Absent when no GPU worker ran.
   */
  device?: Uint8Array[];
}

export interface GroupMemoryCheckpoint {
  /** The identity the kernel gave the memory. The kernel memory names it. */
  resource: bigint;
  maximumPages: number;
  memory: Uint8Array;
}

/**
 * How the frozen host routed the PTYs it created, and what it had yet to
 * give the kernel. The kernel memory holds each PTY, and the pipe of each
 * process that reads the host's standard input with the bytes no program
 * has read yet; this names the PTYs by index.
 */
export interface HostInputCheckpoint {
  /** The PTY the host created for each process it started on one. */
  ptys: [pid: number, ptyIndex: number][];
  /**
   * Each request of the owner that was open, by its number, and the bytes
   * of its record that the kernel had not taken, if any. The kernel memory
   * holds the request under that number, and keeps only one that gives a
   * program its input (`MachineRequests::restored`).
   */
  requests: [id: number, unsent: Uint8Array][];
}

/** What `clone` gave one thread. The kernel memory holds the thread and its
 * slot; it does not hold which slot the thread has. */
export interface ThreadCheckpoint {
  tid: number;
  fnPtr: number;
  argPtr: number;
  stackPtr: number;
  tlsPtr: number;
  ctidPtr: number;
  slot: KernelThreadSlot;
}

export interface ProcessCheckpoint {
  pid: number;
  /** The program the process runs; the kernel holds its argv and environment. */
  programBytes: ArrayBuffer;
  /**
   * The template ID the frozen host gave the program. The stored stack and
   * module state of each thread name it, and it is not a function of the
   * program bytes alone.
   */
  programTemplateId: Uint8Array;
  /** What the frozen host showed for the process in its diagnostics. */
  argv: ProcessMetadataEntry[];
  /** Absent for a process in a memory group: the memory of its group holds
   * its pages, and the kernel memory holds where. */
  memory?: Uint8Array;
  /** The layout the kernel gave the program. The kernel memory holds it too,
   * and refuses a channel that is not where it put one. */
  layout: ProcessLayout;
  /** Every thread but the first, which the process Worker runs. */
  threads: ThreadCheckpoint[];
}
