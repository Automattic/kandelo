import { CH_STATUS, CHANNEL_STATUS_PENDING, CHANNEL_STATUS_IDLE, CH_SYSCALL, CH_ARGS, CH_ARG_SIZE, CH_RETURN, CH_ERRNO, CH_REQUEST_FLAGS, CH_SIG_SIGNUM, CH_SIG_SI_CODE, EXTENSION_REQUEST_MEMORY_GROUP_GROW_V1, EXTENSION_REQUEST_MEMORY_GROUP_BREAK_COW_V1, ERRNO, MEMORY_GROUP_PROTOCOL } from './generated/abi';
import { trapProcessWorker } from './fork-worker-import-exceptions';
import { GroupProcessAddressSpace } from './process-address-space';
import { MEMORY_GROUP_HOST_ACCESS_NO_MEMORY, MEMORY_GROUP_HOST_ACCESS_PROTECTION } from './generated/program-extensions';
import { processDataView, type ProcessDataView, type ProcessMemorySource } from './process-memory-views';
import { waitForChannelCompletion, waitForGroupedChannelCompletion } from './channel-completion-wait';

const SIGKILL = 9;
const EXEC_RETIRE_SIGNAL_CODE = MEMORY_GROUP_PROTOCOL.completion.retirement_codes.exec;

export type GroupedWorkerWait32 = (address: number, expected: number, timeout: bigint) => number;

/** Internal disposable-Worker channel access. Offsets are virtual bytes;
 * grouped guest waits require the admitted instance's replica-bound C entry.
 * Native kernel listeners are separate observers, never substitute guest waits.
 */
export class WorkerChannelIPC {
  constructor(
    private readonly source: ProcessMemorySource,
    readonly offset: number,
    private readonly groupedWait32?: GroupedWorkerWait32,
  ) {
    if (source instanceof GroupProcessAddressSpace && typeof groupedWait32 !== 'function') {
      throw new Error('Grouped kernel imports require their replica-bound translated wait');
    }
  }

  view(): ProcessDataView { return processDataView(this.source); }

  publishAndWait(): void {
    const statusAddress = this.offset + CH_STATUS;
    if (this.source instanceof GroupProcessAddressSpace) {
      this.source.atomicStoreI32(statusAddress, CHANNEL_STATUS_PENDING);
      this.source.notifyKernelObserverI32(statusAddress, 1);
      waitForGroupedChannelCompletion(this.groupedWait32!, statusAddress);
    } else {
      const words = new Int32Array(this.source.buffer);
      Atomics.store(words, statusAddress / 4, CHANNEL_STATUS_PENDING);
      Atomics.notify(words, statusAddress / 4, 1);
      waitForChannelCompletion(words, statusAddress / 4);
    }
    // WHY: exec committed while this host import waited, and Rust answered
    // the request with the exec retirement marker (`kernel_image_request`).
    // Unwind the Worker as kernel_exit and the guest's own syscall glue do.
    // Returning would run more guest code, whose next request reaches a
    // channel the host no longer serves, so exec would wait out its limit.
    const view = this.view();
    if (view.getUint32(this.offset + CH_SIG_SIGNUM, true) === SIGKILL
      && view.getUint32(this.offset + CH_SIG_SI_CODE, true) === EXEC_RETIRE_SIGNAL_CODE) {
      trapProcessWorker();
    }
  }

  /** Grouped-only SDK transport. Rust selects frames and publishes the extent. */
  growPrivate(delta: number): number {
    if (!(this.source instanceof GroupProcessAddressSpace)) throw Error('Private group growth requires its admitted channel');
    let view = this.view();
    view.setUint32(this.offset + CH_SYSCALL, EXTENSION_REQUEST_MEMORY_GROUP_GROW_V1, true);
    for (let arg = 0; arg < 6; arg++) view.setBigUint64(this.offset + CH_ARGS + arg * CH_ARG_SIZE,
      arg === 0 ? BigInt(delta >>> 0) : 0n, true);
    view.setUint32(this.offset + CH_REQUEST_FLAGS, 0, true);
    this.publishAndWait();
    view = this.view();
    const result = view.getBigInt64(this.offset + CH_RETURN, true), errno = view.getUint32(this.offset + CH_ERRNO, true);
    view.setUint32(this.offset + CH_REQUEST_FLAGS, 0, true);
    this.resetStatus();
    if (errno) throw Error(`Kernel refused SDK private growth transport: errno ${errno}`);
    if (result < -1n || result > 65536n) throw Error('Invalid kernel SDK growth result');
    return Number(result) >>> 0;
  }

  /** Grouped-only SDK transport for a copy-on-write break. The kernel picks
   * the frame and rewrites this image's entries; the result is the physical
   * address for the virtual one, or -1 when Rust refused (`ENOMEM`: no free
   * frame; `EFAULT`: the page lost its read rights). The guest helper traps
   * on -1. Any other errno is a transport failure and throws.
   *
   * Channel invariants. This request reuses the caller's own channel, so a
   * guest store may send it only where the channel holds nothing in flight.
   * libc's __do_syscall_impl (libc/glue/channel_syscall.c) has three windows:
   * - Before PENDING, while it writes the request header and arguments with
   *   the channel still IDLE: no store may reach a copy-on-write page; this
   *   request would overwrite that header. Only channel words, which fork
   *   never aliases, are stored there.
   * - From the CH_PENDING atomic store through the CH_IDLE reset (the
   *   completion wait, its heap-safepoint call and the CH_RETURN/CH_ERRNO
   *   reads): no store except the CH_IDLE reset itself, not even to the
   *   channel, since the kernel owns the channel and this request would be
   *   refused. The heap-safepoint bound is stored only after the reset for
   *   this reason; host/test/channel-syscall-pending-window.test.ts checks
   *   the built glue.
   * - After the CH_IDLE reset, while libc copies a completion's data words
   *   into caller buffers and reads the CH_SIG_* record: a copy-on-write
   *   store sends this request first. It writes flags 0, the kernel marks it
   *   REQUEST_FLAG_DEFER_SIGNAL_DELIVERY, and its publication leaves the
   *   signal area and CH_DATA untouched, so the prior record survives.
   * A host caller with this channel PENDING or COMPLETE is refused below. */
  breakCopyOnWrite(address: number): number {
    const { result, errno } = this.requestCopyOnWriteBreak(address);
    if (result === -1n && (errno === ERRNO.ENOMEM || errno === ERRNO.EFAULT)) return -1;
    return this.brokenAddress(result, errno);
  }

  /** The same request for host code in this Worker that writes, waits or
   * notifies through its grouped address space. It answers the physical
   * address, or a negative host-memory access code for a refusal, so the
   * write faults with the kernel's reason (`ENOMEM` or `EFAULT`). */
  breakCopyOnWriteForHost(address: number): number {
    const { result, errno } = this.requestCopyOnWriteBreak(address);
    if (result === -1n && errno === ERRNO.ENOMEM) return MEMORY_GROUP_HOST_ACCESS_NO_MEMORY;
    if (result === -1n && errno === ERRNO.EFAULT) return MEMORY_GROUP_HOST_ACCESS_PROTECTION;
    return this.brokenAddress(result, errno);
  }

  private brokenAddress(result: bigint, errno: number): number {
    if (errno) throw Error(`Kernel refused copy-on-write break transport: errno ${errno}`);
    if (result < 0n || result > 0xffffffffn) throw Error('Invalid kernel copy-on-write result');
    return Number(result);
  }

  private requestCopyOnWriteBreak(address: number): { result: bigint; errno: number } {
    if (!(this.source instanceof GroupProcessAddressSpace)) throw Error('Copy-on-write breaks require their admitted channel');
    // A nested request would overwrite one this channel already carries.
    if (this.source.atomicLoadI32(this.offset + CH_STATUS) !== CHANNEL_STATUS_IDLE) {
      throw Error('Copy-on-write break requested while its channel is busy');
    }
    let view = this.view();
    view.setUint32(this.offset + CH_SYSCALL, EXTENSION_REQUEST_MEMORY_GROUP_BREAK_COW_V1, true);
    for (let arg = 0; arg < 6; arg++) view.setBigUint64(this.offset + CH_ARGS + arg * CH_ARG_SIZE,
      arg === 0 ? BigInt(address >>> 0) : 0n, true);
    view.setUint32(this.offset + CH_REQUEST_FLAGS, 0, true);
    this.publishAndWait();
    view = this.view();
    const result = view.getBigInt64(this.offset + CH_RETURN, true), errno = view.getUint32(this.offset + CH_ERRNO, true);
    view.setUint32(this.offset + CH_REQUEST_FLAGS, 0, true);
    this.resetStatus();
    return { result, errno };
  }

  resetStatus(): void {
    const statusAddress = this.offset + CH_STATUS;
    if (this.source instanceof GroupProcessAddressSpace) {
      this.source.atomicStoreI32(statusAddress, CHANNEL_STATUS_IDLE);
    } else {
      Atomics.store(new Int32Array(this.source.buffer), statusAddress / 4, CHANNEL_STATUS_IDLE);
    }
  }
}
