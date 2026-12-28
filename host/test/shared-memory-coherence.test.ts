import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CH_STATUS,
  CH_SYSCALL,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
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
  const processes = new Map(pids.map((pid) => {
    const memory = sharedMemory();
    return [pid, { pid, memory, source: memory, execGeneration: 0n, channels: [{ pid, memory, source: memory, channelOffset: 0 }] }];
  }));
  const kw = Object.assign(createCentralizedKernelWorkerTestDouble(), {
    config: {}, currentHandlePid: 0, channelTids: new Map(), processes,
  });
  const exports = {
    kernel_drain_wakeup_events: () => 0,
    kernel_get_process_exit_signal: () => 0,
    kernel_set_current_tid: () => 0,
    kernel_settle_wakeup_events: settled,
    kernel_validate_task: () => 0,
  };
  installKernelWorkerTestScratch(
    kw as unknown as Record<string, unknown>, new WebAssembly.Memory({ initial: 2 }), 128, 4,
    { kernelExports: exports, kernelExportNames: Object.keys(exports) as never },
  );
  return { kw, pids, settled };
}

function pendingChannel(h: ReturnType<typeof harness>) {
  const channel = (h.kw as any).processes.get(h.pids[0]).channels[0];
  channel.i32View = new Int32Array(channel.memory.buffer, 0, 1);
  new DataView(channel.memory.buffer).setUint32(CH_SYSCALL, ABI_SYSCALLS.Getpid, true);
  Atomics.store(channel.i32View, CH_STATUS / 4, CHANNEL_STATUS_PENDING);
  return channel;
}

describe("shared memory at the end of a call", () => {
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
      const borrower = { ...processes.get(channel.pid), pid: 4242, execGeneration: 0n, channels: [] };
      processes.set(4242, borrower);
      try {
        expect(h.kw.testAuthority.processQuiescentEpochForTest(channel.pid)).toBe(-1n);
      } finally { processes.delete(4242); }
    });

  });
});
