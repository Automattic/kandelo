import { CH_STATUS, CHANNEL_STATUS_PENDING, CHANNEL_STATUS_IDLE, CH_SYSCALL, CH_ARGS, CH_ARG_SIZE, CH_RETURN, CH_ERRNO, CH_REQUEST_FLAGS, EXTENSION_REQUEST_MEMORY_GROUP_GROW_V1, EXTENSION_REQUEST_MEMORY_GROUP_BREAK_COW_V1, ERRNO } from './generated/abi';
import { GroupProcessAddressSpace } from './process-address-space';
import { processDataView, type ProcessDataView, type ProcessMemorySource } from './process-memory-views';
import { waitForChannelCompletion, waitForGroupedChannelCompletion } from './channel-completion-wait';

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
   * Channel invariants. This request reuses the caller's own channel, so it
   * is safe only where the channel holds nothing still unread:
   * - libc resets IDLE before it copies a completion's data words into
   *   caller buffers and reads the CH_SIG_* record. A copy-on-write store
   *   there sends this request first. It writes flags 0, the kernel marks it
   *   REQUEST_FLAG_DEFER_SIGNAL_DELIVERY, and its publication leaves the
   *   signal area and CH_DATA untouched, so the prior record survives.
   * - While libc writes a request's header with the channel still IDLE
   *   (before PENDING), no store may reach a copy-on-write page; this
   *   request would overwrite that header. Only channel words, which fork
   *   never aliases, are stored there.
   * A host caller with this channel PENDING or COMPLETE is refused below. */
  breakCopyOnWrite(address: number): number {
    if (!(this.source instanceof GroupProcessAddressSpace)) throw Error('Copy-on-write breaks require their admitted channel');
    // The helper asks only from guest code, never while this channel already
    // carries a request: a nested request would overwrite that one's words.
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
    if (result === -1n && (errno === ERRNO.ENOMEM || errno === ERRNO.EFAULT)) return -1;
    if (errno) throw Error(`Kernel refused copy-on-write break transport: errno ${errno}`);
    if (result < 0n || result > 0xffffffffn) throw Error('Invalid kernel copy-on-write result');
    return Number(result) | 0;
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
