/**
 * The kernel's imports for the memory of processes. A process has a memory of
 * its own, or a part of its group's (`ProcessAddressSpace`).
 *
 * An address is a program's own and always comes as 64 bits, so that one import
 * serves programs with 32-bit and with 64-bit pointers. What bounds it is the
 * memory that the process has now. Address 0 is a place like any other: what a
 * null pointer means is up to each system call, and so to the kernel.
 */
import {
  CH_ERRNO, CH_RETURN, CH_STATUS, CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_IDLE, CHANNEL_STATUS_TEARDOWN, ERRNO,
  PROCESS_MEMORY_ACCESS_READ, PROCESS_MEMORY_ACCESS_WRITE,
} from "../generated/abi";
import type { KernelCallbacks } from "./instance";
import { checkedWasmImportMemoryRange, type CheckedMemoryRange } from "./scratch";
import type { KernelPointer, LentMemory } from "./lent-memory";
import { MemoryGroupProtocolFault } from "../shared/memory-group-protocol";
import { fillMemoryBytes } from "../program/memory-fill";
import { GroupProcessAddressSpace, processAddressFromWasm, type ProcessAddressSpace } from "../program/process-address-space";
import { getSnapshotComparatorModule, lookupComparisonMemoryShape } from "../program/process-snapshot-comparator";

const { EFAULT, EINVAL, EIO, ENOMEM, ENOSYS, ESRCH } = ERRNO;

function rangeOf(memory: WebAssembly.Memory, address: bigint, length: number): CheckedMemoryRange {
  return checkedWasmImportMemoryRange(memory, address, length, 8, "process memory", true);
}

/** `callbacks` are read at each call. */
export function processMemoryImports(
  kernel: LentMemory, kernelMemory: WebAssembly.Memory, callbacks: () => KernelCallbacks,
) {
  /** Once for each import: a process that is gone has no other memory. */
  const memoryOf = (pid: number): ProcessAddressSpace | WebAssembly.Memory | undefined => {
    const now = callbacks();
    return now.getProcessAddressSpace ? now.getProcessAddressSpace(pid) : now.getProcessMemory?.(pid);
  };
  /** What is written here, no proof from before covers (`CleanStamp` in
   * crates/runtime-core/src/memory.rs). */
  const changed = (pid: number): void => callbacks().onProcessMemoryChanged?.(pid);
  /** Nothing may be thrown into the kernel. */
  const attempt = (run: () => number): number => {
    try { return run(); } catch { return -EFAULT; }
  };
  /** Let `change` write to the memory of an ordinary process. */
  const change = (pid: number, name: string, write: (memory: WebAssembly.Memory) => void): number => {
    try {
      changed(pid);
      const memory = memoryOf(pid);
      if (!(memory instanceof WebAssembly.Memory)) return -EFAULT;
      write(memory);
      return 0;
    } catch (error) {
      console.error(`${name}: ${String(error)}`);
      return -EFAULT;
    }
  };

  return {
    host_proc_write_bytes: (pid: number, address: bigint, from: KernelPointer, length: number): number => attempt(() => {
      const memory = memoryOf(pid);
      if (!memory) return -EFAULT;
      changed(pid);
      if (!(memory instanceof WebAssembly.Memory)) {
        const at = processAddressFromWasm(address, length, memory.byteLength);
        const bytes = kernel.read(from, length);
        if (bytes === undefined) return -EFAULT;
        memory.writeBytes(at, bytes);
        return 0;
      }
      const { pointer } = rangeOf(memory, address, length);
      const bytes = kernel.read(from, length);
      if (bytes === undefined) return -EFAULT;
      new Uint8Array(memory.buffer).set(bytes, pointer);
      return 0;
    }),

    host_proc_read_bytes: (pid: number, address: bigint, to: KernelPointer, length: number): number => attempt(() => {
      // An invalid place in the kernel must not cost a read.
      if (!kernel.holds(to, length)) return -EFAULT;
      const memory = memoryOf(pid);
      if (!memory) return -EFAULT;
      if (!(memory instanceof WebAssembly.Memory)) {
        const bytes = memory.readBytes(processAddressFromWasm(address, length, memory.byteLength), length);
        return kernel.write(to, bytes) ? 0 : -EFAULT;
      }
      const { pointer } = rangeOf(memory, address, length);
      // From one memory to the other: a copy between would double every read
      // of a shared mapping.
      return kernel.write(to, new Uint8Array(memory.buffer, pointer, length)) ? 0 : -EFAULT;
    }),

    host_proc_validate_range: (pid: number, address: bigint, length: number, access: number): number => {
      if (access !== PROCESS_MEMORY_ACCESS_READ && access !== PROCESS_MEMORY_ACCESS_WRITE) return -EINVAL;
      return attempt(() => {
        const memory = memoryOf(pid);
        if (!memory) return -EFAULT;
        if (memory instanceof WebAssembly.Memory) rangeOf(memory, address, length);
        else {
          memory.checkAccessRange(processAddressFromWasm(address, length, memory.byteLength), length,
            access === PROCESS_MEMORY_ACCESS_READ ? "read" : "write");
        }
        return 0;
      });
    },

    /**
     * Whether a process still has the bytes of a snapshot: 0 if so, 1 if not,
     * and 2 to have the kernel read and compare itself. An answer is about this
     * moment; the kernel relies on it only as far as it has proof
     * (`BoundaryRecord` in crates/runtime-core/src/memory.rs).
     */
    host_proc_compare_bytes: (pid: number, address: bigint, snapshot: KernelPointer, length: number): number =>
      attempt(() => {
        const kept = kernel.address(snapshot, length);
        if (kept === undefined) return -EFAULT;
        const memory = memoryOf(pid);
        if (!memory) return -EFAULT;
        if (!(memory instanceof WebAssembly.Memory)) {
          processAddressFromWasm(address, length, memory.byteLength);
          // The comparator would need the whole memory of the group.
          return 2;
        }
        const { pointer } = rangeOf(memory, address, length);
        if (length === 0) return 0;
        const module = getSnapshotComparatorModule(
          lookupComparisonMemoryShape(kernelMemory), lookupComparisonMemoryShape(memory));
        if (!module) return 2;
        // WHY a new instance each time: one that is kept would keep the memory
        // of the process.
        const instance = new WebAssembly.Instance(module, { env: { kernel: kernelMemory, process: memory } });
        const result = (instance.exports.compare as Function)(BigInt(kept), BigInt(pointer), length);
        return result === 0 || result === 1 ? result : -EIO;
      }),

    /** Give a call that waits its result, and wake it. */
    host_publish_wait_completion: (pid: number, channel: bigint, value: bigint, errno: number): number => {
      try {
        const memory = memoryOf(pid);
        // The kernel publishes to a group itself.
        if (!memory || memory instanceof GroupProcessAddressSpace) return -ESRCH;
        // The program can run once it wakes.
        changed(pid);
        if (!(memory instanceof WebAssembly.Memory)) {
          const base = processAddressFromWasm(channel, CH_ERRNO + 4, memory.byteLength);
          const bytes = new Uint8Array(CH_ERRNO + 4 - CH_RETURN);
          const result = new DataView(bytes.buffer);
          result.setBigInt64(0, value, true);
          result.setUint32(CH_ERRNO - CH_RETURN, errno, true);
          memory.publishBytes(base + CH_RETURN, bytes, base + CH_STATUS, CHANNEL_STATUS_COMPLETE, 1);
          return 0;
        }
        const base = rangeOf(memory, channel, CH_ERRNO + 4).pointer;
        const view = new DataView(memory.buffer);
        view.setBigInt64(base + CH_RETURN, value, true);
        view.setUint32(base + CH_ERRNO, errno, true);
        const status = new Int32Array(memory.buffer, base + CH_STATUS, 1);
        Atomics.store(status, 0, CHANNEL_STATUS_COMPLETE);
        // The thread waits here, and the host's listener may too.
        Atomics.notify(status, 0);
        return 0;
      } catch (error) {
        if (!(error instanceof MemoryGroupProtocolFault)) return -EFAULT;
        callbacks().onHostFault?.(error);
        throw error;
      }
    },

    /** Let the thread of an idle channel end. The kernel closes only channels
     * of ordinary programs. */
    host_close_channel: (pid: number, channel: bigint): void => {
      const memory = memoryOf(pid);
      if (!(memory instanceof WebAssembly.Memory)) return;
      const status = new Int32Array(memory.buffer, rangeOf(memory, channel, CH_STATUS + 4).pointer + CH_STATUS, 1);
      if (Atomics.compareExchange(status, 0, CHANNEL_STATUS_IDLE, CHANNEL_STATUS_TEARDOWN) === CHANNEL_STATUS_IDLE) {
        Atomics.notify(status, 0);
      }
    },

    host_proc_grow_memory: (pid: number, end: bigint): bigint => {
      try {
        changed(pid);
        return BigInt(callbacks().growProcessMemory?.(pid, Number(end)) ?? -ENOSYS);
      } catch { return BigInt(-ENOMEM); }
    },
    host_proc_clear_memory: (pid: number, address: bigint, length: bigint): number =>
      change(pid, "host_proc_clear_memory", (memory) => {
        const range = rangeOf(memory, address, Number(length));
        fillMemoryBytes(memory, range.pointer, range.length, 0);
      }),
    host_proc_copy_memory: (pid: number, from: bigint, to: bigint, length: bigint): number =>
      change(pid, "host_proc_copy_memory", (memory) => {
        const source = rangeOf(memory, from, Number(length)), target = rangeOf(memory, to, Number(length));
        new Uint8Array(memory.buffer).copyWithin(target.pointer, source.pointer, source.end);
      }),
    /** Negative unless the process surely does nothing. */
    host_proc_quiescent_epoch: (pid: number): bigint => callbacks().getProcessQuiescentEpoch?.(pid) ?? -1n,
    // Only a program's own Worker maps memory in it (crates/kernel's fork_core).
    host_proc_map: (): bigint => BigInt(-ENOSYS),
    host_proc_unmap: (): number => -ENOSYS,
    host_proc_make_private: (): number => -ENOSYS,
  };
}
