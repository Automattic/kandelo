import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  WAKEUP_SETTLED_NOT_SHARED,
} from "../src/generated/abi";
import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

function sharedMemory(): WebAssembly.Memory {
  // Two pages, for a whole channel.
  return new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
}

// The kernel keeps shared memory (`SharedMappingTable` in
// crates/runtime-core/src/memory.rs, crates/kernel/src/wasm_api/shared_memory.rs),
// and shared-files.test.ts and direct-shared-memory.test.ts show it with real
// processes. Here is what the host tells the kernel: which process a call was
// answered for, once all that the call wrote is in its memory.
function harness(settle: (completing: number) => number = () => 0) {
  const pids = [61, 62];
  const settled = vi.fn(settle);
  const inherit = vi.fn(() => 0);
  const processes = new Map(pids.map((pid) => {
    const memory = sharedMemory();
    return [pid, { pid, memory, source: memory, channels: [{ pid, memory, source: memory, channelOffset: 0 }] }];
  }));
  const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
    config: {}, currentHandlePid: 0, channelTids: new Map(), pendingCancels: new Set(), processes,
  });
  const exports = {
    kernel_drain_wakeup_events: () => 0,
    kernel_get_process_exit_signal: () => 0,
    kernel_set_current_tid: () => 0,
    kernel_settle_wakeup_events: settled,
    kernel_shared_mapping_inherit: inherit,
    kernel_validate_task: () => 0,
  };
  installKernelWorkerTestScratch(
    kw as unknown as Record<string, unknown>, new WebAssembly.Memory({ initial: 2 }), 128, 4,
    { kernelExports: exports, kernelExportNames: Object.keys(exports) as never },
  );
  return { kw, pids, settled, inherit };
}

function pendingChannel(h: ReturnType<typeof harness>) {
  const channel = (h.kw as any).processes.get(h.pids[0]).channels[0];
  channel.i32View = new Int32Array(channel.memory.buffer, 0, 1);
  channel.consecutiveSyscalls = 0;
  new DataView(channel.memory.buffer).setUint32(CH_SYSCALL, ABI_SYSCALLS.Getpid, true);
  Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
  return channel;
}

describe("shared memory at the end of a call", () => {
  it.each([true, false])("is exchanged after the output is there; whether it works: %s", (works) => {
    const ptr = 0x5000;
    const seen: number[][] = [];
    const h = harness((pid) => {
      seen.push([pid, new Uint8Array(channel.memory.buffer)[ptr]!, Atomics.load(channel.i32View, CH_STATUS / 4)]);
      return works ? 0 : WAKEUP_SETTLED_NOT_SHARED;
    });
    const channel = pendingChannel(h);
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: vi.fn() });
    (h.kw as any).completeChannel(
      channel, ABI_SYSCALLS.Read, [0, ptr, 1], undefined, 1, 0, [{ ptr, bytes: new Uint8Array([0x6d]) }],
    );
    expect(seen[0]).toEqual([channel.pid, 0x6d, CHANNEL_STATUS_PENDING]);
    expect(seen.slice(1).every(([pid]) => pid === 0)).toBe(true);
    const view = new DataView(channel.memory.buffer);
    expect(view.getBigInt64(CH_RETURN, true)).toBe(works ? 1n : -5n);
    expect(view.getUint32(CH_ERRNO, true)).toBe(works ? 0 : 5);
    expect(Atomics.load(channel.i32View, CH_STATUS / 4)).toBe(CHANNEL_STATUS_COMPLETE);
  });

  it("is left alone for a thread of an image that exec replaced", () => {
    const h = harness();
    const channel = pendingChannel(h);
    const replacement = sharedMemory();
    (h.kw as any).processes.set(channel.pid, { pid: channel.pid, memory: replacement, source: replacement, channels: [] });
    h.kw.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: vi.fn() });
    (h.kw as any).completeChannel(channel, ABI_SYSCALLS.Getpid, [], undefined, 0, 0, []);
    expect(h.settled).toHaveBeenCalled();
    expect(h.settled.mock.calls.every(([pid]) => pid === 0)).toBe(true);
  });

  it("goes to a forked child, or the errno says why not", () => {
    const h = harness();
    expect(h.kw.inheritProcessSharedMappings(61, 62)).toBe(0);
    h.inherit.mockReturnValue(-12);
    expect(h.kw.inheritProcessSharedMappings(61, 62)).toBe(-12);
    expect(h.inherit.mock.calls).toEqual([[61, 62], [61, 62]]);
  });

  // `host_proc_quiescent_epoch` (`CleanStamp` in runtime-core memory.rs):
  // an epoch only while no guest code of the process can run, and a new one
  // after anything that can change its memory.
  describe("quiescent epoch", () => {
    function addSibling(h: ReturnType<typeof harness>, status: number) {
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
      const h = harness();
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
      const h = harness();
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
      const h = harness();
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
});
