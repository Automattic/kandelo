import { describe, expect, it, vi } from "vitest";

import {
  CentralizedKernelWorker,
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion, KernelScratchError } from "../src/kernel-scratch";
import {
  createWasmPosixKernelTestHarness,
  WasmPosixKernel,
} from "../src/kernel";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import {
  ABI_SYSCALLS,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_DATA_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  POSIX_NGROUPS_MAX,
  POSIX_PATH_MAX_BYTES,
  SYSCALL_ARGS,
} from "../src/generated/abi";

const EFAULT = 14;
const EIO = 5;
const ENOMEM = 12;
const EINVAL = 22;
interface TestChannel {
  pid: number;
  memory: WebAssembly.Memory;
  source: WebAssembly.Memory;
  channelOffset: number;
  i32View: Int32Array;
  consecutiveSyscalls: number;
  handling: boolean;
}

interface ScratchHarness {
  worker: CentralizedKernelWorker & Record<string, any>;
  channel: TestChannel;
  kernelBytes: Uint8Array;
  processBytes: Uint8Array;
  kernelExports: Record<string, unknown>;
  scratchTestInstance: WebAssembly.Instance;
  kernelMemory: WebAssembly.Memory;
  scratchRegion: ReturnType<typeof allocateKernelScratchRegion>;
  allocateScratchRegionAt: (
    pointer: number,
    capacity: number,
    label: string,
  ) => ReturnType<typeof allocateKernelScratchRegion>;
  scratchOffset: number;
  scratchEnd: number;
  transferOffset: number;
  handleChannel: ReturnType<typeof vi.fn>;
  handleGuestIo: ReturnType<typeof vi.fn>;
  completeChannel: ReturnType<typeof vi.fn>;
  completeChannelRaw: ReturnType<typeof vi.fn>;
}

function sharedMemory(pages: number): WebAssembly.Memory {
  return new WebAssembly.Memory({
    initial: pages,
    maximum: pages,
    shared: true,
  });
}

function makeScratchHarness(
  ptrWidth: 4 | 8 = 4,
  excludedExports: readonly string[] = [],
): ScratchHarness {
  const pid = 41;
  const scratchOffset = 4096;
  const scratchEnd = scratchOffset + CH_TOTAL_SIZE;
  const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
  // Keep the mailbox disjoint from caller address zero and ordinary test
  // buffers. The production layout likewise reserves channel storage outside
  // application pointer ranges; overlapping them here would make a genuine
  // dispatch overwrite the very caller bytes a boundary test is inspecting.
  const processMemory = sharedMemory(8);
  const channelOffset = 6 * 65_536;
  const kernelBytes = new Uint8Array(kernelMemory.buffer);
  const processBytes = new Uint8Array(processMemory.buffer);
  let worker!: CentralizedKernelWorker & Record<string, any>;
  let kernelExports!: Record<string, unknown>;
  const transferOffset = 2 * 65_536;
  let nextScratchAllocationPointer = scratchOffset;
  const gate = new KernelEntryGate();
  const rawScratchTestInstance = createKernelScratchTestInstance(
    ptrWidth,
    kernelMemory,
    () => kernelExports,
    () =>
      ptrWidth === 8
        ? BigInt(nextScratchAllocationPointer)
        : nextScratchAllocationPointer,
    4,
    undefined,
    excludedExports,
  );
  const scratchTestInstance = createKernelEntryGatedInstance(
    rawScratchTestInstance,
    gate,
  );
  const allocateScratchRegionAt = (
    pointer: number,
    capacity: number,
    label: string,
  ): ReturnType<typeof allocateKernelScratchRegion> => {
    nextScratchAllocationPointer = pointer;
    try {
      return allocateKernelScratchRegion(
        kernelMemory,
        scratchTestInstance.exports.kernel_alloc_scratch as (
          size: number,
        ) => number | bigint,
        capacity,
        ptrWidth,
        label,
        scratchTestInstance,
      );
    } finally {
      nextScratchAllocationPointer = scratchOffset;
    }
  };
  const scratchRegion = allocateScratchRegionAt(
    scratchOffset,
    CH_TOTAL_SIZE,
    "test kernel syscall scratch",
  );
  const channel: TestChannel = {
    pid,
    memory: processMemory,
    source: processMemory,
    channelOffset,
    i32View: new Int32Array(
      processMemory.buffer,
      channelOffset,
      CH_TOTAL_SIZE / Int32Array.BYTES_PER_ELEMENT,
    ),
    consecutiveSyscalls: 0,
    handling: true,
  };
  const completeChannelRaw = vi.fn();
  const completeChannel = vi.fn();
  const handleChannel = vi.fn(
    (
      pointer: number | bigint = scratchOffset,
      _capacity: number = CH_TOTAL_SIZE,
      _pid: number = pid,
      _retryToken: bigint = 0n,
    ) => {
      const view = new DataView(kernelMemory.buffer, Number(pointer));
      const syscall = view.getUint32(CH_SYSCALL, true);
      const iovPtr = Number(view.getBigInt64(CH_ARGS + CH_ARG_SIZE, true));
      const transferred =
        syscall === ABI_SYSCALLS.Read ||
        syscall === ABI_SYSCALLS.Write ||
        syscall === ABI_SYSCALLS.Pread ||
        syscall === ABI_SYSCALLS.Pwrite
          ? Number(view.getBigInt64(CH_ARGS + 2 * CH_ARG_SIZE, true))
          : iovPtr === 0
            ? 0
            : new DataView(kernelMemory.buffer).getUint32(iovPtr + 4, true);
      view.setBigInt64(CH_RETURN, BigInt(transferred), true);
      view.setUint32(CH_ERRNO, 0, true);
      return 0;
    },
  );
  const handleGuestIo = vi.fn((pointer: number | bigint) => {
    const view = new DataView(kernelMemory.buffer, Number(pointer));
    const random = view.getUint32(CH_SYSCALL, true) === ABI_SYSCALLS.Getrandom;
    const address = BigInt.asUintN(ptrWidth * 8, view.getBigInt64(CH_ARGS + (random ? 0 : 1) * CH_ARG_SIZE, true));
    const length = BigInt.asUintN(ptrWidth * 8, view.getBigInt64(CH_ARGS + (random ? 1 : 2) * CH_ARG_SIZE, true));
    const error = length > 0x7fff_ffffn ? EINVAL
      : length > 0n && (address === 0n || address + length > BigInt(processBytes.length)) ? EFAULT : 0;
    view.setBigInt64(CH_RETURN, error ? -1n : length, true);
    view.setUint32(CH_ERRNO, error, true);
    return error ? -error : Number(length);
  });
  kernelExports = {
    kernel_handle_channel: handleChannel,
    kernel_handle_guest_call: handleGuestIo,
    kernel_dequeue_signal: () => 0,
    // PTY input drains kernel wakeup events; these fixtures queue none.
    kernel_drain_wakeup_events: () => 0,
    kernel_get_socket_timeout_ms: () => -1n,
    kernel_is_fd_nonblock: () => 0,
    kernel_get_process_exit_signal: () => 0,
    kernel_set_current_tid: () => 0,
    // The kernel records each syscall for its trace and history
    // (crates/runtime-core/src/syscall_trace.rs); these fixtures keep none.
    kernel_trace_syscall: () => undefined,
    kernel_syscall_history: () => 0,
    kernel_process_detached: () => undefined,
  };
  worker =
    createCentralizedKernelWorkerTestDouble() as CentralizedKernelWorker &
      Record<string, any>;
  worker.testAuthority.initializeKernelForTest({
    instance: scratchTestInstance,
    gate,
    mainScratch: scratchRegion,
    tcpScratch: scratchRegion,
  });
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    getPtrWidth: () => ptrWidth,
    guestTidForChannel: () => pid,
    getReadinessDeadline: () => 0,
    isRegisteredChannel: () => true,
    completeChannel: (...args: any[]) => {
      // The suite observes the syscall completion contract, not the private
      // lexical entry token threaded through the production implementation.
      const semanticArgs = args.slice(0, 7);
      if (
        args.length >= 9 &&
        Array.isArray(args[6]) &&
        args[6].length === 0 &&
        (args[4] === -1 || args[3] === undefined)
      ) {
        // Error-only completion sites now spell the empty detached-output
        // slot solely to reach the trailing entry token. Preserve the former
        // six-argument observable completion shape.
        semanticArgs.length = 6;
      }
      completeChannel(...semanticArgs);
    },
    completeChannelRaw: (...args: any[]) => {
      // Likewise, relisten policy and entry authority are internal to the
      // worker and must not become assertion inputs.
      completeChannelRaw(...args.slice(0, 3));
    },
    relistenChannel: vi.fn(),
  });
  worker.currentHandlePid = 0;
  worker.processes = new Map([
    [
      pid,
      {
        pid,
        memory: processMemory,
        source: processMemory,
        channels: [channel],
        ptrWidth,
      },
    ],
  ]);
  worker.pendingSelectRetries = new Map();

  kernelBytes.fill(0xa5, scratchEnd, scratchEnd + 16_384);
  return {
    worker,
    channel,
    kernelBytes,
    processBytes,
    kernelExports,
    scratchTestInstance,
    kernelMemory,
    scratchRegion,
    allocateScratchRegionAt,
    scratchOffset,
    scratchEnd,
    transferOffset,
    handleChannel,
    handleGuestIo,
    completeChannel,
    completeChannelRaw,
  };
}

function prepareGenericSyscallHarness(
  harness: ScratchHarness,
  ptrWidth: 4 | 8,
): void {
  harness.worker.config = {};
  harness.worker.channelTids = new Map();
  harness.worker.processes = new Map([
    [
      harness.channel.pid,
      {
        pid: harness.channel.pid,
        memory: harness.channel.memory,
        source: harness.channel.source,
        channels: [harness.channel],
        ptrWidth,
      },
    ],
  ]);
}

function dispatchScratchBoundarySyscall(harness: ScratchHarness): void {
  harness.worker.testAuthority.dispatchScratchBoundarySyscallForTest(
    harness.channel,
  );
}

function writeChannelSyscall(
  harness: ScratchHarness,
  syscall: number,
  args: bigint[],
): void {
  const request = new DataView(
    harness.channel.memory.buffer,
    harness.channel.channelOffset,
    CH_TOTAL_SIZE,
  );
  request.setUint32(CH_SYSCALL, syscall, true);
  for (let index = 0; index < 6; index++) {
    request.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, args[index] ?? 0n, true);
  }
}

function dispatchScratchBoundarySyscallWithArgs(
  harness: ScratchHarness,
  syscall: number,
  args: readonly number[] | readonly bigint[],
): void {
  writeChannelSyscall(
    harness,
    syscall,
    args.map((value) => BigInt(value)),
  );
  dispatchScratchBoundarySyscall(harness);
}

it("passes each syscall to the kernel's trace and forgets it with the exact registration", () => {
  const harness = makeScratchHarness();
  prepareGenericSyscallHarness(harness, 4);
  const { worker, channel } = harness;
  const traced = vi.fn();
  const forgotten = vi.fn();
  harness.kernelExports.kernel_trace_syscall = traced;
  harness.kernelExports.kernel_process_detached = forgotten;
  // AT_FDCWD (-100) checks the sign of the high half; a wasm32 `long` is
  // 32 bits, so the program's third argument arrives as 2.
  dispatchScratchBoundarySyscallWithArgs(harness, ABI_SYSCALLS.Fcntl, [-100, 1, 0x1_0000_0002]);

  expect(traced).toHaveBeenCalledTimes(1);
  const [pid, , nr, a0lo, a0hi, a1lo, a1hi, a2lo, a2hi] = traced.mock.calls[0];
  expect([pid, nr]).toEqual([channel.pid, ABI_SYSCALLS.Fcntl]);
  expect([a0lo >>> 0, a0hi >>> 0]).toEqual([0xffff_ff9c, 0xffff_ffff]);
  expect([a1lo, a1hi]).toEqual([1, 0]);
  expect([a2lo, a2hi]).toEqual([2, 0]);

  expect(worker.deactivateProcess(channel.pid, sharedMemory(2))).toBe(false);
  expect(forgotten).not.toHaveBeenCalled();
  expect(worker.deactivateProcess(channel.pid, channel.memory)).toBe(true);
  expect(forgotten).toHaveBeenCalledWith(channel.pid);
});

function expectScratchTailUntouched(harness: ScratchHarness): void {
  const tail = harness.kernelBytes.subarray(
    harness.scratchEnd,
    harness.scratchEnd + 16_384,
  );
  expect(tail.every((byte) => byte === 0xa5)).toBe(true);
}

describe("kernel-owned file publication rename", () => {
  it.each([4, 8] as const)("lends both paths through checked %i-byte scratch pointers", (width) => {
    const harness = makeScratchHarness(width);
    const rename = vi.fn((oldPtr: number | bigint, oldLen: number, newPtr: number | bigint, newLen: number) => {
      expect(typeof oldPtr).toBe(width === 8 ? "bigint" : "number");
      expect(typeof newPtr).toBe(width === 8 ? "bigint" : "number");
      const decode = (ptr: number | bigint, length: number) => new TextDecoder().decode(
        harness.kernelBytes.subarray(Number(ptr), Number(ptr) + length),
      );
      expect(decode(oldPtr, oldLen)).toBe("/run/staged");
      expect(decode(newPtr, newLen)).toBe("/run/current");
      expect(Number(newPtr)).toBe(Number(oldPtr) + oldLen);
      return 0;
    });
    harness.kernelExports.kernel_rootfs_rename_file = rename;
    harness.worker.rootfsRenameFile("/run/staged", "/run/current");
    expect(rename).toHaveBeenCalledOnce();
    expectScratchTailUntouched(harness);
  });

  it.each([-2, 1])("preserves errno or rejects an invalid native result %s", (result) => {
    const harness = makeScratchHarness();
    harness.kernelExports.kernel_rootfs_rename_file = () => result;
    try {
      harness.worker.rootfsRenameFile("/run/staged", "/run/current");
      throw new Error("rename unexpectedly succeeded");
    } catch (error) {
      expect(error).toBeInstanceOf(KernelScratchError);
      expect((error as KernelScratchError).errno).toBe(result === -2 ? 2 : EIO);
    }
    expectScratchTailUntouched(harness);
  });

  it("reports an unavailable optional export", () => {
    const harness = makeScratchHarness(4, ["kernel_rootfs_rename_file"]);
    expect(() => harness.worker.rootfsRenameFile("/run/staged", "/run/current"))
      .toThrow(/rootfs rename failed/);
    expectScratchTailUntouched(harness);
  });

  it("refuses reentry before invoking the namespace mutation", () => {
    const harness = makeScratchHarness();
    const rename = vi.fn();
    harness.kernelExports.kernel_rootfs_rename_file = rename;
    harness.kernelExports.kernel_exec_target_size = () => {
      expect(() => harness.worker.rootfsRenameFile("/run/staged", "/run/current"))
        .toThrow(/cannot run while kernel_exec_target_size is active/);
      return 0n;
    };
    expect(harness.worker.execTargetSize(100, 1)).toBe(0n);
    expect(rename).not.toHaveBeenCalled();
  });
});

describe("filesystem inspection admission", () => {
  function inspectionHarness(width: 4 | 8, variant: "directory" | "resources") {
    const harness = makeScratchHarness(width);
    const budget = harness.worker.rootfsTransportMetadataBudget();
    const baseline = budget.used;
    const multiplier = variant === "directory" ? 4 : 2;
    const held = budget.reserve(budget.limit - baseline - 16 * multiplier - 8);
    const offsets: number[] = [];
    let retained = false;
    let builds = 0;
    let small = false;
    let cleanup: "ok" | "errno" | "data" | "trap" = "ok";
    let nativeTrap = false;
    const produce = (start: number, pointer: number | bigint, capacity: number) => {
      const offset = start >>> 0;
      offsets.push(offset);
      expect(capacity).toBeGreaterThan(0);
      if (offset === 0xffff_ffff) {
        if (cleanup === "errno") return -EIO;
        if (cleanup === "data") return 1;
        if (cleanup === "trap") throw new Error("inspection cleanup trapped");
        retained = false;
        return 0;
      }
      if (offset === 0) {
        builds++;
        retained = true;
      }
      if (nativeTrap) throw new Error("inspection read trapped");
      if (small || offset >= 32) {
        retained = false;
        return 0;
      }
      new Uint8Array(harness.kernelMemory.buffer, Number(pointer), 16).fill(0);
      return 16;
    };
    harness.kernelExports.kernel_rootfs_inspect_directory = (_path: number | bigint, _length: number,
      offset: number, pointer: number | bigint, capacity: number) => produce(offset, pointer, capacity);
    harness.kernelExports.kernel_rootfs_lazy_resource_limits = produce;
    return { harness, budget, baseline, held, offsets, get retained() { return retained; }, get builds() { return builds; },
      read: () => {
        if (variant === "directory") return harness.worker.rootfsReadDirectory("/state");
        const resources = harness.worker.rootfsLazyResourceLimits();
        try { return [...resources]; } finally { resources.dispose(); }
      },
      retry: () => { small = true; },
      failCleanup: (value: typeof cleanup) => { cleanup = value; },
      trapRead: () => { nativeTrap = true; } };
  }

  for (const width of [4, 8] as const) {
    for (const variant of ["directory", "resources"] as const) {
      it(`reclaims a refused ${variant} snapshot and retries without a fatal latch at width ${width}`, () => {
        const fixture = inspectionHarness(width, variant);
        const before = fixture.budget.used;
        try {
          expect(fixture.read).toThrow(expect.objectContaining({ code: "ENOMEM", errno: ENOMEM }));
          expect(fixture.offsets).toEqual([0, 16, 0xffff_ffff]);
          expect(fixture.retained).toBe(false);
          expect(fixture.builds).toBe(1);
          expect(fixture.budget.used).toBe(before);
        } finally { fixture.held.release(); }
        expect(fixture.budget.used).toBe(fixture.baseline);
        fixture.retry();
        expect(fixture.read()).toEqual([]);
        expect(fixture.builds).toBe(2);
        expect(fixture.budget.used).toBe(fixture.baseline);
        expectScratchTailUntouched(fixture.harness);
      });

      for (const outcome of ["errno", "data", "trap"] as const) {
        it(`keeps failed ${variant} cleanup ${outcome} fatal at width ${width}`, () => {
          const fixture = inspectionHarness(width, variant);
          fixture.failCleanup(outcome);
          try {
            expect(fixture.read).toThrow();
            expect(fixture.offsets).toEqual([0, 16, 0xffff_ffff]);
            expect(fixture.retained).toBe(true);
          } finally { fixture.held.release(); }
          expect(fixture.budget.used).toBe(fixture.baseline);
          fixture.retry();
          expect(fixture.read).toThrow();
          expect(fixture.offsets).toEqual([0, 16, 0xffff_ffff]);
        });
      }

      it(`does not reinterpret an unexpected ${variant} admission exception at width ${width}`, () => {
        const fixture = inspectionHarness(width, variant);
        const reserve = fixture.budget.reserve.bind(fixture.budget);
        const spy = vi.spyOn(fixture.budget, "reserve").mockImplementationOnce(bytes => {
          const reservation = reserve(bytes);
          return { get size() { return reservation.size; }, release: () => reservation.release(),
            resize: () => { throw new Error("unexpected reservation failure"); } };
        });
        try {
          expect(fixture.read).toThrow();
          expect(fixture.offsets).toEqual([0]);
        } finally { spy.mockRestore(); fixture.held.release(); }
        expect(fixture.budget.used).toBe(fixture.baseline);
        fixture.retry();
        expect(fixture.read).toThrow();
        expect(fixture.offsets).toEqual([0]);
      });

      it(`does not reenter a trapped ${variant} inspection at width ${width}`, () => {
        const fixture = inspectionHarness(width, variant);
        fixture.trapRead();
        try {
          expect(fixture.read).toThrow();
          expect(fixture.offsets).toEqual([0]);
        } finally { fixture.held.release(); }
        fixture.retry();
        expect(fixture.read).toThrow();
        expect(fixture.offsets).toEqual([0]);
      });
    }
  }
});

describe("kernel scratch transfer capacity regressions", () => {
  it("binds allocator authority to the same shared kernel memory", () => {
    const kernelMemory = sharedMemory(2);
    const instance = createKernelScratchTestInstance(
      4,
      kernelMemory,
      () => ({}),
      () => 4096,
    );
    const region = allocateKernelScratchRegion(
      kernelMemory,
      instance.exports.kernel_alloc_scratch as (size: number) => number,
      32,
      4,
      "shared test kernel scratch",
      instance,
    );

    region.withLease((scratch) => {
      scratch.copyFrom(new Uint8Array([1, 2, 3, 4]));
    });

    expect(instance.exports.memory).toBe(kernelMemory);
    expect(new Uint8Array(kernelMemory.buffer, 4096, 4)).toEqual(
      new Uint8Array([1, 2, 3, 4]),
    );
  });

  it("chunks PTY input at the exact scratch capacity and capacity + 1", () => {
    for (const length of [CH_TOTAL_SIZE, CH_TOTAL_SIZE + 1]) {
      const harness = makeScratchHarness();
      const ptyWrite = vi.fn(
        (_ptyIdx: number, _pointer: number, chunkLength: number) => chunkLength,
      );
      harness.kernelExports.kernel_pty_master_write = ptyWrite;
      harness.worker.testAuthority.configureScratchBoundaryHooksForTest({
      });

      harness.worker.ptyMasterWrite(3, new Uint8Array(length).fill(0x31));

      expect(ptyWrite.mock.calls.map((call) => call[2])).toEqual(
        length === CH_TOTAL_SIZE ? [CH_TOTAL_SIZE] : [CH_TOTAL_SIZE, 1],
      );
      expectScratchTailUntouched(harness);
    }
  });

  // This used to cover the System V segment path too, through
  // `writeSysvShmRange`. The host no longer stages segment bytes at all: the
  // SysV byte mirror is Rust-owned and the kernel reads and writes its own
  // `IpcTable` segments directly, so there is no host scratch staging left on
  // that path to defend. The pipe path keeps the identical defence.

  it("accepts exact TCP scratch capacity and rejects capacity plus one", () => {
    const harness = makeScratchHarness();
    const tcpScratchOffset = 96_000;
    const tcpCapacity = 65_536;
    const tcpTail = harness.kernelBytes.subarray(
      tcpScratchOffset + tcpCapacity,
      tcpScratchOffset + tcpCapacity + 16,
    );
    tcpTail.fill(0xa5);
    const inject = vi.fn((...args: number[]) => {
      const pointer = args[11];
      const length = args[12];
      expect(pointer).toBe(tcpScratchOffset);
      expect(length).toBe(tcpCapacity);
      expect(harness.kernelBytes[pointer]).toBe(0x55);
      expect(harness.kernelBytes[pointer + length - 1]).toBe(0x55);
      return 0;
    });
    const tcpScratchRegion = harness.allocateScratchRegionAt(
      tcpScratchOffset,
      tcpCapacity,
      "test kernel TCP scratch",
    );
    harness.worker.testAuthority.replaceTcpScratchForScratchBoundaryTest(
      tcpScratchRegion,
    );
    harness.worker.processes = new Map([[41, {}]]);
    harness.kernelExports.kernel_inject_datagram = inject;
    harness.worker.testAuthority.configureScratchBoundaryHooksForTest({
    });
    const datagram = (data: Uint8Array) => ({
      srcAddr: new Uint8Array([10, 0, 0, 1]),
      srcPort: 1000,
      dstAddr: new Uint8Array([10, 0, 0, 2]),
      dstPort: 2000,
      data,
    });

    expect(
      (harness.worker as any).injectUdpDatagram(
        41,
        datagram(new Uint8Array(tcpCapacity).fill(0x55)),
      ),
    ).toBe(0);
    expect(
      (harness.worker as any).injectUdpDatagram(
        41,
        datagram(new Uint8Array(tcpCapacity + 1).fill(0x66)),
      ),
    ).toBe(90);

    expect(inject).toHaveBeenCalledOnce();
    expect(tcpTail).toEqual(new Uint8Array(16).fill(0xa5));
    expectScratchTailUntouched(harness);
  });

  it("accepts PATH_MAX minus one cwd bytes and rejects PATH_MAX before copying", () => {
    const exact = makeScratchHarness();
    const exactPath = "x".repeat(POSIX_PATH_MAX_BYTES - 1);
    const exactSetCwd = vi.fn(
      (pid: number, pointer: number, length: number) => {
        expect(pid).toBe(41);
        expect(pointer).toBe(exact.scratchOffset);
        expect(length).toBe(POSIX_PATH_MAX_BYTES - 1);
        expect(exact.kernelBytes.slice(pointer, pointer + length)).toEqual(
          new TextEncoder().encode(exactPath),
        );
        return 0;
      },
    );
    exact.kernelExports.kernel_set_cwd = exactSetCwd;

    exact.worker.setCwd(41, exactPath);

    expect(exactSetCwd).toHaveBeenCalledOnce();
    expectScratchTailUntouched(exact);

    const oversized = makeScratchHarness();
    const oversizedSetCwd = vi.fn(() => -36);
    oversized.kernelExports.kernel_set_cwd = oversizedSetCwd;
    const scratchBeforeRejection = oversized.kernelBytes.slice(
      oversized.scratchOffset,
      oversized.scratchEnd,
    );

    expect(() =>
      oversized.worker.setCwd(41, "x".repeat(POSIX_PATH_MAX_BYTES)),
    ).toThrow(/cwd|PATH_MAX|too long/i);

    expect(oversizedSetCwd).not.toHaveBeenCalled();
    expect(
      oversized.kernelBytes.slice(
        oversized.scratchOffset,
        oversized.scratchEnd,
      ),
    ).toEqual(scratchBeforeRejection);
    expectScratchTailUntouched(oversized);
  });

  it("fails loudly when the required bounded cwd export is absent", () => {
    const harness = makeScratchHarness(4, ["kernel_set_cwd"]);
    const scratchBefore = harness.kernelBytes.slice(
      harness.scratchOffset,
      harness.scratchEnd,
    );

    expect(() => harness.worker.setCwd(41, "/tmp")).toThrow(
      "Kernel missing required kernel_set_cwd export",
    );
    expect(
      harness.kernelBytes.slice(harness.scratchOffset, harness.scratchEnd),
    ).toEqual(scratchBefore);
    expectScratchTailUntouched(harness);
  });

  it("generates the logical getgroups return bound", () => {
    expect(SYSCALL_ARGS[ABI_SYSCALLS.Getgroups][0]?.copyOutLength).toEqual({
      type: "return-value",
      multiplier: 4,
      maxValue: POSIX_NGROUPS_MAX,
    });
  });

  it.each([
    ["wasm32", 4, "read", ABI_SYSCALLS.Read],
    ["wasm32", 4, "write", ABI_SYSCALLS.Write],
    ["wasm64", 8, "read", ABI_SYSCALLS.Read],
    ["wasm64", 8, "write", ABI_SYSCALLS.Write],
  ] as const)(
    "rejects a null positive-count %s %s buffer before kernel dispatch",
    (_pointerKind, pointerWidth, _name, syscallNr) => {
      const harness = makeScratchHarness(pointerWidth);
      prepareGenericSyscallHarness(harness, pointerWidth);
      writeChannelSyscall(harness, syscallNr, [7n, 0n, 1n]);

      dispatchScratchBoundarySyscall(harness);

      expect(harness.handleChannel).not.toHaveBeenCalled();
      expect(harness.completeChannel).toHaveBeenCalledWith(
        harness.channel,
        syscallNr,
        [7, 0, 1, 0, 0, 0],
        undefined,
        -1,
        EFAULT,
      );
      expectScratchTailUntouched(harness);
    },
  );

  it("rejects an out-of-range source through the kernel guest-write range check", () => {
    const harness = makeScratchHarness();
    const source = harness.processBytes.byteLength - 8;

    dispatchScratchBoundarySyscallWithArgs(harness, ABI_SYSCALLS.Write, [
      7n,
      BigInt(source),
      BigInt(CH_DATA_SIZE + 1),
      0n,
      0n,
      0n,
    ]);

    expect(harness.handleChannel).not.toHaveBeenCalled();
    expect(harness.handleGuestIo).toHaveBeenCalledOnce();
    expect(harness.completeChannel.mock.calls[0]?.slice(4, 6)).toEqual([-1, EFAULT]);
    expectScratchTailUntouched(harness);
  });

  it("rejects an out-of-range destination through the kernel guest-read range check", () => {
    const harness = makeScratchHarness();
    const destination = harness.processBytes.byteLength - 8;

    dispatchScratchBoundarySyscallWithArgs(harness, ABI_SYSCALLS.Read, [
      7n,
      BigInt(destination),
      BigInt(CH_DATA_SIZE + 1),
      0n,
      0n,
      0n,
    ]);

    expect(harness.handleChannel).not.toHaveBeenCalled();
    expect(harness.handleGuestIo).toHaveBeenCalledOnce();
    expect(harness.completeChannel.mock.calls[0]?.slice(4, 6)).toEqual([-1, EFAULT]);
    expectScratchTailUntouched(harness);
  });

  // The SysV msgsnd/msgrcv/msgctl/shmctl/semctl scratch-boundary cases that
  // stood here died with their subject. They proved the HOST's translation of
  // caller-native structures into the fixed kernel scratch wire: the
  // native-`long` msgbuf prefix, the cmd-dependent IPC_STAT/IPC_SET direction,
  // and the permission-aware semctl array sizing. None of that crosses the
  // scratch channel any more — those arguments are declared
  // KernelDereferenced, so the kernel reads and writes the caller's memory
  // itself. The equivalent proofs now live in Rust beside the layouts:
  // `crates/runtime-core/src/ipc_wire.rs` and
  // `crates/runtime-core/src/guest_ptr.rs`.

  it("delegates a reportable-size refusal without staging a payload", () => {
    const harness = makeScratchHarness();
    prepareGenericSyscallHarness(harness, 4);
    const request = new DataView(
      harness.channel.memory.buffer,
      harness.channel.channelOffset,
      CH_TOTAL_SIZE,
    );
    request.setUint32(CH_SYSCALL, ABI_SYSCALLS.Read, true);
    request.setBigInt64(CH_ARGS, 7n, true);
    request.setBigInt64(CH_ARGS + CH_ARG_SIZE, 1024n, true);
    request.setBigInt64(CH_ARGS + 2 * CH_ARG_SIZE, -1n, true);

    expect(() => dispatchScratchBoundarySyscall(harness)).not.toThrow();

    expect(harness.handleChannel).not.toHaveBeenCalled();
    expect(harness.handleGuestIo).toHaveBeenCalledOnce();
    expect(harness.completeChannel.mock.calls[0]?.slice(4, 6)).toEqual([-1, EINVAL]);
    expectScratchTailUntouched(harness);
  });

  it.each([4, 8] as const)(
    "rejects invalid positive-length wasm%s scalar socket data ranges before dispatch",
    (pointerWidth) => {
      const length = 16;
      for (const testCase of [
        ["send", ABI_SYSCALLS.Send],
        ["recv", ABI_SYSCALLS.Recv],
        ["sendto", ABI_SYSCALLS.Sendto],
        ["recvfrom", ABI_SYSCALLS.Recvfrom],
      ] as const) {
        for (const pointerKind of [
          "null",
          "one-byte-short",
          "negative",
          "unsafe-high",
        ] as const) {
          const harness = makeScratchHarness(pointerWidth);
          prepareGenericSyscallHarness(harness, pointerWidth);
          const rawPointer = pointerKind === "null"
            ? 0n
            : pointerKind === "one-byte-short"
              ? BigInt(harness.processBytes.byteLength - length + 1)
              : pointerKind === "negative"
                ? -1n
                : 1n << 60n;
          writeChannelSyscall(harness, testCase[1], [
            7n,
            rawPointer,
            BigInt(length),
            0n,
            0n,
            0n,
          ]);

          dispatchScratchBoundarySyscall(harness);

          expect(harness.handleChannel, testCase[0]).not.toHaveBeenCalled();
          const completedErrnos = [
            ...harness.completeChannel.mock.calls.map((call) => call[5]),
            ...harness.completeChannelRaw.mock.calls.map((call) => call[2]),
          ];
          expect(completedErrnos, testCase[0]).toEqual([EFAULT]);
          expectScratchTailUntouched(harness);
        }
      }
    },
  );

  it("rejects a one-byte-short ioctl caller range before scratch mutation", () => {
    const harness = makeScratchHarness(4);
    prepareGenericSyscallHarness(harness, 4);
    const invalidPointer = harness.processBytes.byteLength - 3;
    writeChannelSyscall(harness, ABI_SYSCALLS.Ioctl, [
      7n,
      0x541bn,
      BigInt(invalidPointer),
    ]);

    dispatchScratchBoundarySyscall(harness);

    expect(harness.handleChannel).not.toHaveBeenCalled();
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      ABI_SYSCALLS.Ioctl,
      [7, 0x541b, invalidPointer, 0, 0, 0],
      undefined,
      -1,
      EFAULT,
    );
    expectScratchTailUntouched(harness);
  });
});
