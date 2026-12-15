import {
  ABI_SYSCALLS,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_DATA,
  CH_DATA_SIZE,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_RETURN,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  EXTENSION_REQUEST_PSYNC_V1,
} from "./generated/abi";
import {
  PSYNC_SEM_POST,
  PSYNC_SEM_TRYWAIT,
  SYSCALL_PACKET_ARGS_OFFSET,
  SYSCALL_PACKET_BYTES,
  SYSCALL_PACKET_NUMBER_OFFSET,
  SYSCALL_PACKET_RETURN_OFFSET,
} from "./generated/program-extensions";

/**
 * Experimental subkernel: a process Worker calls its own instance of the
 * kernel module over the shared kernel memory, under one lock that every
 * kernel entry takes. Node only, main threads only, behind
 * `experimentalSubkernel`.
 */
export interface SubkernelShare {
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
  lockAddress: number;
  doorbellAddress: number;
  scratchAddress: number;
}

const SPINS = 256;
const SYS_READ = 3;
const SYS_WRITE = 4;
const EAGAIN = 11;

export class SubkernelLock {
  readonly #word: Int32Array;
  readonly #index: number;

  constructor(memory: WebAssembly.Memory, address: number) {
    this.#word = new Int32Array(memory.buffer);
    this.#index = address >>> 2;
  }

  acquire(): void {
    const word = this.#word;
    const index = this.#index;
    let state = Atomics.compareExchange(word, index, 0, 1);
    if (state === 0) return;
    for (let spin = 0; spin < SPINS; spin++) {
      if (Atomics.load(word, index) === 0 && Atomics.compareExchange(word, index, 0, 1) === 0) return;
    }
    if (state !== 2) state = Atomics.exchange(word, index, 2);
    while (state !== 0) {
      Atomics.wait(word, index, 2);
      state = Atomics.exchange(word, index, 2);
    }
  }

  release(): void {
    if (Atomics.exchange(this.#word, this.#index, 0) === 2) Atomics.notify(this.#word, this.#index, 1);
  }
}

function ringSubkernelDoorbell(memory: WebAssembly.Memory, address: number): void {
  const word = new Int32Array(memory.buffer, address, 1);
  Atomics.add(word, 0, 1);
  Atomics.notify(word, 0);
}

function instantiateSubkernel(
  share: SubkernelShare,
  processMemory: WebAssembly.Memory,
  pid: number,
): Record<string, Function> {
  const kernelBytes = () => new Uint8Array(share.memory.buffer);
  const processBytes = () => new Uint8Array(processMemory.buffer);
  const inProcess = (target: number, address: bigint, length: number): number => {
    const start = Number(address);
    if (target !== pid || start < 0 || start + length > processMemory.buffer.byteLength) return -1;
    return start;
  };
  const implemented: Record<string, Function> = {
    host_proc_read_bytes: (target: number, address: bigint, destination: number, length: number): number => {
      const start = inProcess(target, address, length);
      if (start < 0) return -14;
      kernelBytes().set(processBytes().subarray(start, start + length), destination);
      return 0;
    },
    host_proc_write_bytes: (target: number, address: bigint, source: number, length: number): number => {
      const start = inProcess(target, address, length);
      if (start < 0) return -14;
      processBytes().set(kernelBytes().subarray(source, source + length), start);
      return 0;
    },
    host_proc_validate_range: (target: number, address: bigint, length: number): number =>
      inProcess(target, address, length) < 0 ? -14 : 0,
    host_proc_quiescent_epoch: (): bigint => -1n,
    host_is_thread_worker: (): number => 0,
  };
  const env: WebAssembly.ModuleImports = { memory: share.memory };
  for (const { module, name, kind } of WebAssembly.Module.imports(share.module)) {
    if (module !== "env" || kind !== "function") continue;
    env[name] = (implemented[name] as WebAssembly.ImportValue | undefined) ?? (() => {
      throw new Error(`subkernel: host import ${name} is not available on a process Worker`);
    });
  }
  return new WebAssembly.Instance(share.module, { env }).exports as Record<string, Function>;
}

function eligible(view: DataView, packet: number, number: number): boolean {
  if (number === ABI_SYSCALLS.Getpid) return true;
  const arg = (index: number) => view.getBigInt64(packet + SYSCALL_PACKET_ARGS_OFFSET + index * 8, true);
  if (number === SYS_READ || number === SYS_WRITE) {
    const length = arg(2);
    return length >= 0n && length <= BigInt(CH_DATA_SIZE);
  }
  if (number === EXTENSION_REQUEST_PSYNC_V1) {
    const operation = arg(0);
    return operation === BigInt(PSYNC_SEM_POST) || operation === BigInt(PSYNC_SEM_TRYWAIT);
  }
  return false;
}

export function createSubkernelSyscallImport(
  share: SubkernelShare,
  processMemory: WebAssembly.Memory,
  pid: number,
): (packet: number | bigint, capacity: number, flags: number) => number {
  const kernel = instantiateSubkernel(share, processMemory, pid);
  const setCurrentTid = kernel.kernel_set_current_tid as (pid: number, tid: number) => number;
  const handleChannel = kernel.kernel_handle_channel_direct as (scratch: number, capacity: number, pid: number) => number;
  const drainPending = kernel.kernel_host_drain_pending as () => number;
  const lock = new SubkernelLock(share.memory, share.lockAddress);
  const base = share.scratchAddress;
  return (packetAddress, capacity, flags) => {
    const packet = Number(packetAddress);
    if (flags !== 0 || (capacity >>> 0) < SYSCALL_PACKET_BYTES) return 0;
    const guest = new DataView(processMemory.buffer);
    if (packet <= 0 || packet + SYSCALL_PACKET_BYTES > guest.byteLength) return 0;
    const number = guest.getInt32(packet + SYSCALL_PACKET_NUMBER_OFFSET, true);
    if (!eligible(guest, packet, number)) return 0;
    const args: bigint[] = [];
    for (let index = 0; index < 6; index++) {
      args.push(guest.getBigInt64(packet + SYSCALL_PACKET_ARGS_OFFSET + index * 8, true));
    }
    const transfer = number === SYS_READ || number === SYS_WRITE;
    const userBuffer = Number(args[1]);
    const length = Number(args[2]);
    if (transfer && (userBuffer < 0 || userBuffer + length > guest.byteLength)) return 0;
    let result: bigint;
    lock.acquire();
    try {
      const kernelView = new DataView(share.memory.buffer);
      const kernelBytes = new Uint8Array(share.memory.buffer);
      kernelView.setUint32(base + CH_SYSCALL, number, true);
      kernelView.setUint32(base + CH_REQUEST_FLAGS, 0, true);
      for (let index = 0; index < 6; index++) {
        const value = transfer && index === 1 ? BigInt(base + CH_DATA) : args[index]!;
        kernelView.setBigInt64(base + CH_ARGS + index * CH_ARG_SIZE, value, true);
      }
      if (number === SYS_WRITE) {
        kernelBytes.set(new Uint8Array(processMemory.buffer, userBuffer, length), base + CH_DATA);
      }
      if (setCurrentTid(pid, pid) !== 0) return 0;
      handleChannel(base, CH_TOTAL_SIZE, pid);
      const value = kernelView.getBigInt64(base + CH_RETURN, true);
      const errno = kernelView.getUint32(base + CH_ERRNO, true);
      if (errno === EAGAIN && transfer) return 0;
      if (errno !== 0 && errno !== EAGAIN && errno > 4095) {
        throw new Error(`subkernel: syscall ${number} returned internal status ${errno}`);
      }
      if (number === SYS_READ && errno === 0 && value > 0n) {
        new Uint8Array(processMemory.buffer).set(
          kernelBytes.subarray(base + CH_DATA, base + CH_DATA + Number(value)),
          userBuffer,
        );
      }
      if (drainPending() !== 0) ringSubkernelDoorbell(share.memory, share.doorbellAddress);
      result = errno === 0 ? value : BigInt(-errno);
    } finally {
      lock.release();
    }
    new DataView(processMemory.buffer).setBigInt64(packet + SYSCALL_PACKET_RETURN_OFFSET, result, true);
    return 1;
  };
}

export const SUBKERNEL_SCRATCH_BYTES = CH_TOTAL_SIZE;
