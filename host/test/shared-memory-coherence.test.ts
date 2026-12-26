import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
} from "../src/generated/abi";
import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";
import { WasmPosixKernel } from "../src/kernel";
import {
  createKernelSharedMappingStub,
  SYSV_MIRROR_EXPORT_NAMES,
  type SysvMirrorStub,
  type SysvMirrorStubOptions,
} from "./support/kernel-shared-mapping-stub";

function sharedMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
}

/**
 * Give a bare worker test double just enough kernel to resolve the SysV
 * mirror entry points, for the boundary early-out tests that have no other
 * kernel needs.
 */
function installSysvMirrorScratch(kw: unknown, sysv: SysvMirrorStub): void {
  installKernelWorkerTestScratch(
    kw as Record<string, unknown>,
    new WebAssembly.Memory({ initial: 2, maximum: 2 }),
    128,
    4,
    {
      kernelExports: { ...sysv.exports },
      kernelExportNames: [...SYSV_MIRROR_EXPORT_NAMES],
    },
  );
}

function writeChannelSyscall(
  channel: { memory: WebAssembly.Memory; channelOffset: number },
  syscallNr: number,
  args: readonly bigint[],
): void {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  view.setUint32(CH_SYSCALL, syscallNr, true);
  for (let index = 0; index < 6; index++) {
    view.setBigInt64(
      CH_ARGS + index * CH_ARG_SIZE,
      args[index] ?? 0n,
      true,
    );
  }
}

// The kernel keeps anonymous regions, SysV attachments and its own files
// coherent. The merge itself is tested in `crates/runtime-core/src/memory.rs`
// and across processes in direct-shared-memory.test.ts; here is what the host
// decides: whose memory to synchronize, and when.
describe("shared-mapping coherence boundary", () => {
  it("rejects a stale pre-exec memory generation at a coherence boundary", () => {
    const pid = 41;
    const stale = sharedMemory();
    const replacement = sharedMemory();
    const sysv = createKernelSharedMappingStub();
    const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
      processes: new Map([[pid, { pid, memory: replacement, source: replacement, channels: [] }]]),
      sharedMappings: new Map(),
      kernelSharedMappingPids: new Set([pid]),
    });
    installSysvMirrorScratch(kw, sysv);

    (kw as any).synchronizeSharedMemoryForBoundary({ pid, memory: stale }, "entry");
    expect(sysv.calls).toEqual([]);

    (kw as any).synchronizeSharedMemoryForBoundary({ pid, memory: replacement }, "entry");
    expect(sysv.calls).toHaveLength(1);
  });

  it("skips coherence scans when no process has shared mappings", () => {
    const pid = 51;
    const process = { pid, memory: sharedMemory() };
    const processes = new Map([[pid, process]]);
    const getProcess = vi.spyOn(processes, "get");
    const sharedMappings = new Map<number, Map<number, unknown>>();
    const getPosixMappings = vi.spyOn(sharedMappings, "get");
    const sysv = createKernelSharedMappingStub();
    const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
      processes,
      sharedMappings,
    });
    installSysvMirrorScratch(kw, sysv);

    (kw as any).synchronizeSharedMemoryForBoundary(process);

    expect(getProcess).toHaveBeenCalledWith(pid);
    expect(getPosixMappings).not.toHaveBeenCalled();
    // The SysV half is Rust-owned, so "no scan" means the kernel was never
    // entered at all -- not that a host container was left unread.
    expect(sysv.calls).toEqual([]);
  });

  it.each(["host file", "kernel-owned"])(
    "runs coherence scans while %s shared mappings exist",
    (mappingKind) => {
      const pid = 52;
      const process = { pid, memory: sharedMemory() };
      const sharedMappings = mappingKind === "host file"
        ? new Map([[pid, new Map()]])
        : new Map<number, Map<number, unknown>>();
      const getPosixMappings = vi.spyOn(sharedMappings, "get");
      const sysv = createKernelSharedMappingStub();
      const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
        processes: new Map([[pid, process]]),
        sharedMappings,
      });
      installSysvMirrorScratch(kw, sysv);
      if (mappingKind === "kernel-owned") {
        sysv.seed(pid, 0x3000, { segId: 9, size: 256, readOnly: false });
        // The host's cached boundary predicate, as a shmat/fork/exec site
        // would have refreshed it from the kernel.
        (kw as any).kernelSharedMappingPids = new Set([pid]);
      }

      (kw as any).synchronizeSharedMemoryForBoundary(process);

      // One real map read proves the scan of host-mounted files ran without
      // replacing authority-bearing methods.
      expect(getPosixMappings).toHaveBeenCalledTimes(1);
      expect(getPosixMappings).toHaveBeenCalledWith(pid);

      // The kernel is entered only for a process that holds one of its
      // shared mappings, so a machine with none pays nothing for it.
      expect(sysv.callsTo("kernel_shared_mapping_sync_process")).toEqual(
        mappingKind === "kernel-owned"
          ? [{
            name: "kernel_shared_mapping_sync_process",
            args: [pid, 0],
          }]
          : [],
      );
    },
  );
});

function sysvHarness(options: SysvMirrorStubOptions = {}) {
  const pids = [61, 62, 63];
  const mapAddr = 0x3000;
  const size = 256;
  const segId = 9;
  const memories = new Map(pids.map((pid) => [pid, sharedMemory()]));
  const kernelMemory = new WebAssembly.Memory({ initial: 2 });
  const segment = new Uint8Array(size);
  const syntheticMemorySyscalls: Array<{
    syscallNr: number;
    args: bigint[];
  }> = [];
  const validateTask = vi.fn(() => 0);
  const handleChannel = vi.fn((channelPtr: number | bigint) => {
    const view = new DataView(
      kernelMemory.buffer,
      Number(channelPtr),
      CH_TOTAL_SIZE,
    );
    syntheticMemorySyscalls.push({
      syscallNr: view.getUint32(CH_SYSCALL, true),
      args: Array.from(
        { length: 6 },
        (_, index) =>
          view.getBigInt64(CH_ARGS + index * CH_ARG_SIZE, true),
      ),
    });
    const syscallNr = view.getUint32(CH_SYSCALL, true);
    view.setBigInt64(
      CH_RETURN,
      syscallNr === ABI_SYSCALLS.Mmap ? -1n : 0n,
      true,
    );
    view.setUint32(
      CH_ERRNO,
      syscallNr === ABI_SYSCALLS.Mmap ? 12 : 0,
      true,
    );
    return 0;
  });
  const sysv = createKernelSharedMappingStub(options);
  const processes = new Map(pids.map((pid) => {
    const memory = memories.get(pid)!;
    return [pid, { pid, memory, source: memory, channels: [{ pid, memory, source: memory, channelOffset: 0 }] }];
  }));
  const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
    currentHandlePid: 0,
    channelTids: new Map(),
    processes,
    sharedMappings: new Map(),
    // The byte mirror is Rust-owned; the host caches only the per-pid
    // predicate that gates its syscall-boundary early-out.
    kernelSharedMappingPids: new Set(pids.slice(0, 2)),
  });
  sysv.seed(pids[0], mapAddr, { segId, size, readOnly: false });
  sysv.seed(pids[1], mapAddr, { segId, size, readOnly: false });
  installKernelWorkerTestScratch(
    kw as unknown as Record<string, unknown>,
    kernelMemory,
    128,
    4,
    {
      kernelExports: {
        kernel_get_process_exit_signal: () => 0,
        kernel_handle_channel: handleChannel,
        kernel_set_current_tid: () => 0,
        // The kernel records each syscall for its trace and history
        // (crates/runtime-core/src/syscall_trace.rs); these fixtures keep none.
        kernel_trace_syscall: () => undefined,
        kernel_syscall_history: () => 0,
        kernel_syscall_history_forget: () => undefined,
        kernel_validate_task: validateTask,
        ...sysv.exports,
      },
      kernelExportNames: [
        ...SYSV_MIRROR_EXPORT_NAMES,
        "kernel_get_process_exit_signal",
        "kernel_handle_channel",
        "kernel_set_current_tid",
        "kernel_syscall_history",
        "kernel_syscall_history_forget",
        "kernel_trace_syscall",
        "kernel_validate_task",
      ],
    },
  );
  return {
    kw,
    handleChannel,
    mapAddr,
    memories,
    pids,
    segment,
    segId,
    size,
    syntheticMemorySyscalls,
    sysv,
    validateTask,
  };
}

describe("kernel-owned shared-mapping boundary failures", () => {
  function pendingChannel(h: ReturnType<typeof sysvHarness>) {
    const channel = (h.kw as any).processes.get(h.pids[0]).channels[0];
    channel.i32View = new Int32Array(channel.memory.buffer, 0, 1);
    channel.consecutiveSyscalls = 0;
    Object.assign(h.kw as any, {
      config: {},
      pendingCancels: new Set(),
    });
    writeChannelSyscall(channel, ABI_SYSCALLS.Getpid, []);
    Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
    return channel;
  }

  it.each([-5, -12, 1])("rejects boundary export result %i before dispatch and completes EIO once", (result) => {
    const h = sysvHarness({
      fail: { kernel_shared_mapping_sync_process: result },
    });
    const channel = pendingChannel(h);
    const relisten = vi.fn();
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      (h.kw as any).handleSyscall(channel);
      const view = new DataView(channel.memory.buffer);
      expect(h.handleChannel).not.toHaveBeenCalled();
      // Raw error completion contains one further synchronization attempt;
      // it catches that failure rather than replaying the syscall.
      expect(h.sysv.callsTo("kernel_shared_mapping_sync_process")).toEqual([
        { name: "kernel_shared_mapping_sync_process", args: [channel.pid, 3] },
        { name: "kernel_shared_mapping_sync_process", args: [channel.pid, 0] },
      ]);
      expect(view.getBigInt64(CH_RETURN, true)).toBe(-5n);
      expect(view.getUint32(CH_ERRNO, true)).toBe(5);
      if (result < 0) {
        expect(error).toHaveBeenCalledWith(
          `[completeChannel] shared-memory synchronization failed for pid=${channel.pid}:`,
          expect.objectContaining({
            message: `Cannot synchronize kernel shared mappings for pid=${channel.pid}: boundary=completion, status=${result}`,
          }),
        );
      }
      expect(Atomics.load(channel.i32View, CH_STATUS / 4)).toBe(CHANNEL_STATUS_COMPLETE);
      expect(relisten).toHaveBeenCalledExactlyOnceWith(channel);
    } finally { error.mockRestore(); }
  });

  it("dispatches and completes normally when the real sync export succeeds", () => {
    const h = sysvHarness();
    const channel = pendingChannel(h);
    const relisten = vi.fn();
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    (h.kw as any).handleSyscall(channel);
    const view = new DataView(channel.memory.buffer);
    expect(h.handleChannel).toHaveBeenCalledTimes(1);
    expect(h.sysv.callsTo("kernel_shared_mapping_sync_process")).toHaveLength(2);
    expect(view.getBigInt64(CH_RETURN, true)).toBe(0n);
    expect(view.getUint32(CH_ERRNO, true)).toBe(0);
    expect(Atomics.load(channel.i32View, CH_STATUS / 4)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(relisten).toHaveBeenCalledExactlyOnceWith(channel);
  });

  it("tells the kernel which boundary each sync is", () => {
    const h = sysvHarness();
    const channel = pendingChannel(h);
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: vi.fn() });
    (h.kw as any).handleSyscall(channel);
    writeChannelSyscall(channel, ABI_SYSCALLS.Getpid, []);
    Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
    (h.kw as any).handleSyscall(channel);
    // Entry (3): no kernel-file work. Completion (0): pull peers, refresh.
    expect(h.sysv.callsTo("kernel_shared_mapping_sync_process").map((c) => c.args))
      .toEqual([[channel.pid, 3], [channel.pid, 0], [channel.pid, 3], [channel.pid, 0]]);
  });

  it("treats a completion without a recorded entry, or with output bytes, as a completion", () => {
    const h = sysvHarness();
    const channel = pendingChannel(h);
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: vi.fn() });
    (h.kw as any).completeChannel(channel, ABI_SYSCALLS.Getpid, [], undefined, 0, 0, []);
    (h.kw as any).completeChannel(
      channel, ABI_SYSCALLS.Read, [0, 0x5000, 1], undefined, 1, 0,
      [{ ptr: 0x5000, bytes: new Uint8Array([0x6d]) }],
    );
    expect(h.sysv.callsTo("kernel_shared_mapping_sync_process")).toEqual([
      { name: "kernel_shared_mapping_sync_process", args: [channel.pid, 0] },
      { name: "kernel_shared_mapping_sync_process", args: [channel.pid, 0] },
    ]);
  });

  // `host_proc_quiescent_epoch` (`CleanStamp` in runtime-core memory.rs):
  // an epoch only while no guest code of the process can run, and a new one
  // after anything that can change its memory.
  describe("quiescent epoch", () => {
    function addSibling(h: ReturnType<typeof sysvHarness>, status: number) {
      const channel = (h.kw as any).processes.get(h.pids[0]).channels[0];
      const registration = (h.kw as any).processes.get(h.pids[0]);
      const siblingOffset = 0x8000;
      const sibling = {
        pid: channel.pid,
        memory: channel.memory,
        source: channel.source,
        channelOffset: siblingOffset,
        i32View: new Int32Array(channel.memory.buffer, siblingOffset, 1),
      };
      Atomics.store(sibling.i32View, CH_STATUS / 4, status);
      registration.channels.push(sibling);
      return sibling;
    }

    it("is reported only while every thread channel is pending", () => {
      const h = sysvHarness();
      const channel = pendingChannel(h);
      const epoch = () => h.kw.testAuthority.processQuiescentEpochForTest(channel.pid);
      expect(epoch()).toBeGreaterThanOrEqual(0n);
      const sibling = addSibling(h, CHANNEL_STATUS_COMPLETE);
      expect(epoch()).toBe(-1n);
      Atomics.store(sibling.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
      expect(epoch()).toBeGreaterThanOrEqual(0n);
      // A thread whose channel was attached but has made no syscall yet.
      Atomics.store(sibling.i32View, CH_STATUS / 4, 0);
      expect(epoch()).toBe(-1n);
      Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_COMPLETE);
      Atomics.store(sibling.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
      expect(epoch()).toBe(-1n);
    });

    it("is never reported for an unknown process or one whose memory is borrowed", () => {
      const h = sysvHarness();
      const channel = pendingChannel(h);
      expect(h.kw.testAuthority.processQuiescentEpochForTest(9999)).toBe(-1n);
      const processes = (h.kw as any).processes as Map<number, any>;
      const borrower = { ...processes.get(channel.pid), pid: 4242, channels: [] };
      processes.set(4242, borrower);
      try {
        expect(h.kw.testAuthority.processQuiescentEpochForTest(channel.pid)).toBe(-1n);
      } finally { processes.delete(4242); }
    });

    it("changes when a completion is materialized and when it is published", () => {
      const h = sysvHarness();
      const channel = pendingChannel(h);
      const epoch = () => h.kw.testAuthority.processQuiescentEpochForTest(channel.pid);
      const before = epoch();
      const prepared = {
        kind: "marshalled", outputWrites: [], retVal: 0, errVal: 0,
        materialized: false, relistenRequested: false,
      };
      (h.kw as any).materializePreparedChannelCompletion(channel, prepared);
      const materialized = epoch();
      expect(materialized).toBeGreaterThan(before);
      (h.kw as any).publishPreparedChannelCompletion(channel, prepared);
      expect(epoch()).toBe(-1n);
      Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
      expect(epoch()).toBeGreaterThan(materialized);
    });
  });

  it.each([-5, 0])("completes a detached output with sync result %i without hiding its effects", (result) => {
    let channel: ReturnType<typeof pendingChannel>;
    const ptr = 0x5000;
    const observed: number[] = [];
    const h = sysvHarness({ fail: {
      get kernel_shared_mapping_sync_process() {
        observed.push(new Uint8Array(channel.memory.buffer)[ptr]);
        return result;
      },
    } });
    channel = pendingChannel(h);
    const relisten = vi.fn();
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      (h.kw as any).completeChannel(
        channel, ABI_SYSCALLS.Read, [0, ptr, 1], undefined, 1, 0,
        [{ ptr, bytes: new Uint8Array([0x6d]) }],
      );
      expect(observed).toEqual([0x6d]);
      expect(new Uint8Array(channel.memory.buffer)[ptr]).toBe(0x6d);
      const view = new DataView(channel.memory.buffer);
      expect(view.getBigInt64(CH_RETURN, true)).toBe(BigInt(result < 0 ? -5 : 1));
      expect(view.getUint32(CH_ERRNO, true)).toBe(result < 0 ? 5 : 0);
      expect(Atomics.load(channel.i32View, CH_STATUS / 4)).toBe(CHANNEL_STATUS_COMPLETE);
      expect(relisten).toHaveBeenCalledExactlyOnceWith(channel);
      expect(h.handleChannel).not.toHaveBeenCalled();
    } finally { error.mockRestore(); }
  });

  it.each([-5, 0])("materializes outputs before sync result %i without replaying effects", (result) => {
    let channel: ReturnType<typeof pendingChannel>;
    const ptr = 0x5000;
    const observed: number[] = [];
    const h = sysvHarness({ fail: {
      get kernel_shared_mapping_sync_process() {
        observed.push(new Uint8Array(channel.memory.buffer)[ptr]);
        return result;
      },
    } });
    channel = pendingChannel(h);
    const relisten = vi.fn();
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const prepared = {
      kind: "marshalled", outputWrites: [{ ptr, bytes: new Uint8Array([0x6d]) }],
      retVal: 1, errVal: 0, materialized: false, relistenRequested: true,
    };
    try {
      // Exercise the actual completion materializer with an independently
      // owned output. No boundary hook replaces the real export call.
      (h.kw as any).materializePreparedChannelCompletion(channel, prepared);
      expect(observed).toEqual([0x6d]);
      expect(prepared.outputWrites).toEqual([]);
      expect(prepared.retVal).toBe(result < 0 ? -5 : 1);
      expect(prepared.errVal).toBe(result < 0 ? 5 : 0);
      expect(prepared.materialized).toBe(true);
      new Uint8Array(channel.memory.buffer)[ptr] = 0x7e;
      (h.kw as any).materializePreparedChannelCompletion(channel, prepared);
      expect(observed).toEqual([0x6d]);
      expect(new Uint8Array(channel.memory.buffer)[ptr]).toBe(0x7e);
      (h.kw as any).publishPreparedChannelCompletion(channel, prepared);
      const view = new DataView(channel.memory.buffer);
      expect(view.getBigInt64(CH_RETURN, true)).toBe(BigInt(result < 0 ? -5 : 1));
      expect(view.getUint32(CH_ERRNO, true)).toBe(result < 0 ? 5 : 0);
      expect(Atomics.load(channel.i32View, CH_STATUS / 4)).toBe(CHANNEL_STATUS_COMPLETE);
      expect(relisten).toHaveBeenCalledExactlyOnceWith(channel);
    } finally { error.mockRestore(); }
  });
});

describe("SysV SHM coherence and lifecycle", () => {
  // The publish/refresh byte protocol itself -- disjoint-run merging, version
  // arithmetic, SHM_RDONLY refusal, the sole-observer deferral and the
  // stale-observer refresh -- is Rust-owned and covered by the
  // `SharedMappingTable` unit tests in `crates/runtime-core/src/memory.rs`.
  // What remains here is the host<->kernel contract: which entry point runs,
  // with which arguments, in what order relative to mmap/munmap and the
  // exact-entry gate, and what the host does when one of them refuses.

  it("inherits and releases a child's attachments as single kernel transactions", () => {
    const h = sysvHarness();
    const childBytes = h.memories.get(h.pids[2])!.buffer.byteLength;

    h.kw.inheritProcessSharedMappings(h.pids[0], h.pids[2]);

    // Attachment records and the byte mirror commit together inside the
    // kernel, so the host issues one call rather than interleaving shmat,
    // record_mapping and a segment read per attachment.
    expect(h.sysv.callsTo("kernel_shared_mapping_inherit")).toEqual([
      {
        name: "kernel_shared_mapping_inherit",
        args: [h.pids[0], h.pids[2], BigInt(childBytes)],
      },
    ]);
    expect(h.sysv.count(h.pids[2])).toBe(1);

    (h.kw as any).releaseAllSharedMemoryForProcess(h.pids[2]);
    expect(h.sysv.callsTo("kernel_shared_mapping_release_process"))
      .toEqual([
        {
          name: "kernel_shared_mapping_release_process",
          args: [h.pids[2], 0, 1],
        },
      ]);
    expect(h.sysv.count(h.pids[2])).toBe(0);

    // A second teardown of the same pid must not manufacture a second detach.
    (h.kw as any).releaseAllSharedMemoryForProcess(h.pids[2]);
    expect(h.sysv.count(h.pids[2])).toBe(0);
  });

  it("fails teardown loudly when the kernel cannot settle the attachments", () => {
    const h = sysvHarness({
      fail: { kernel_shared_mapping_release_process: -5 },
    });

    expect(() => {
      (h.kw as any).releaseAllSharedMemoryForProcess(h.pids[0]);
    }).toThrow(/Cannot release kernel shared mappings for pid=61: errno 5/);

    // The kernel keeps the mirror when a detach cannot be proven, so the
    // attachment is still on record rather than silently forgotten.
    expect(h.sysv.count(h.pids[0])).toBe(1);
  });

  it("leaves the child with no attachments when inheritance is refused", () => {
    const h = sysvHarness({
      fail: { kernel_shared_mapping_inherit: -12 },
    });

    expect(() => h.kw.inheritProcessSharedMappings(h.pids[0], h.pids[2]))
      .toThrow(/Kernel shared-mapping inheritance failed for pid=63: errno 12/);
    expect(h.sysv.count(h.pids[2])).toBe(0);
  });

  it("passes shmdt to the kernel without a synthetic unmap", () => {
    const h = sysvHarness();
    const pid = h.pids[0];
    const process = (h.kw as any).processes.get(pid);
    const channel = process.channels[0];
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({
      relistenChannel: vi.fn(),
    });
    writeChannelSyscall(channel, ABI_SYSCALLS.Shmdt, [BigInt(h.mapAddr)]);

    h.kw.testAuthority.dispatchScratchBoundarySyscallForTest(channel);

    expect(h.syntheticMemorySyscalls.map(({ syscallNr }) => syscallNr))
      .toEqual([ABI_SYSCALLS.Shmdt]);
  });
});
