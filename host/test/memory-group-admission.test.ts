import { describe, expect, it, vi } from 'vitest';
import { createCentralizedKernelWorkerTestDouble } from '../src/kernel-worker';
import { KernelEntryGate, createKernelEntryGatedInstance, KernelReentrantEntryError } from '../src/kernel-entry-gate';
import { allocateKernelScratchRegion } from '../src/kernel-scratch';
import { CH_TOTAL_SIZE, MEMORY_GROUP_PROTOCOL as P, PROCESS_STATE_RUNNING } from '../src/generated/abi';
import { createKernelScratchTestInstance } from './support/kernel-scratch-instance';

// Explicit wire replies only. Real ownership and Worker retirement are checked
// in group-memory-worker-boundary and the Rust/SDK suites.
const GENERATION = 0x8000000100000003n, SERIAL = 0xfffffffffffffff1n;
function harness(pointerWidth: 4 | 8 = 4) {
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 8 }), gate = new KernelEntryGate();
  const implementations: Record<string, any> = {
    kernel_get_process_state: () => PROCESS_STATE_RUNNING,
    kernel_memory_group_protocol_version: () => P.version,
    kernel_memory_group_capabilities: () => P.capability_admission | P.mapping.capability | P.place.capability,
    kernel_get_process_exec_generation: (pid: number, pointer: number | bigint, capacity: number) => {
      expect(pid).toBe(100); expect(capacity).toBe(8);
      new DataView(memory.buffer).setBigUint64(Number(pointer), GENERATION, true); return 8;
    },
    kernel_memory_group_task_receipt: (pid: number, tid: number, pointer: number | bigint, capacity: number) => {
      expect(capacity).toBe(P.receipt_bytes);
      const data = new DataView(memory.buffer, Number(pointer), capacity), f = P.receipt_fields;
      data.setUint32(f.group, 23, true); data.setUint32(f.pid, pid, true); data.setUint32(f.tid, tid, true);
      data.setUint32(f.reserved, 0, true); data.setBigUint64(f.serial, SERIAL, true); data.setBigUint64(f.generation, GENERATION, true);
      return capacity;
    },
    kernel_memory_group_snapshot: (group: number, pointer: number | bigint, capacity: number) => {
      expect(capacity).toBe(P.snapshot_bytes);
      const values = { group, maximumPages: 1024, maximumProcesses: 4, maximumTasks: 8,
        accepting: 1, processes: 1, tasks: 2, quarantinedTasks: 1, backings: 3, images: 2 };
      const view = new DataView(memory.buffer, Number(pointer), capacity);
      for (const [name, offset] of Object.entries(P.snapshot_fields)) view.setUint32(offset, values[name as keyof typeof values], true);
      return capacity;
    },
    // The process has a place in a group, and no other memory will do.
    kernel_program_take_memory: (_pid: number, _channel: bigint, place: bigint) => place === SERIAL ? 0 : -22,
    kernel_kgpu_state: () => 0,
  };
  const raw = createKernelScratchTestInstance(pointerWidth, memory, () => implementations,
    () => pointerWidth === 8 ? 4096n : 4096, 4, Object.keys(implementations));
  const instance = createKernelEntryGatedInstance(raw, gate);
  const scratch = allocateKernelScratchRegion(memory, instance.exports.kernel_alloc_scratch as (size: number) => number | bigint,
    CH_TOTAL_SIZE, pointerWidth, 'group admission test', instance);
  const worker = createCentralizedKernelWorkerTestDouble();
  worker.testAuthority.initializeKernelForTest({ instance, gate, mainScratch: scratch });
  return { worker, instance, implementations, memory };
}
describe('kernel-Worker memory group metadata transport', () => {
  it('refuses a native registration for an admitted grouped image', () => {
    const { worker } = harness();
    const memory = new WebAssembly.Memory({ initial: 3, maximum: 3, shared: true });
    expect(() => worker.registerProcess(100, memory, [65536])).toThrow('did not take the memory of a program');
  });
  it.each([4, 8] as const)('uses scoped metadata and exact unsigned receipts at kernel width %s', async width => {
    const { worker, implementations, memory } = harness(width);
    const snapshot = worker.inspectMemoryGroup(23);
    expect(snapshot).toMatchObject({ group: 23, accepting: true, tasks: 2, quarantinedTasks: 1, backings: 3, images: 2 });
    new Uint8Array(memory.buffer, 4096, 128).fill(0);
    expect(snapshot).toMatchObject({ group: 23, tasks: 2 });
    expect(Object.isFrozen(snapshot)).toBe(true);
  });
  it('refuses busy result-bearing calls without retaining any later operation', () => {
    const { worker, instance, implementations } = harness();
    const snapshot = vi.spyOn(implementations, 'kernel_memory_group_snapshot');
    const calls = [() => worker.inspectMemoryGroup(23), () => worker.inspectMemoryGroupUsage(23),];
    calls.push(() => worker.registerGroupProgram({} as any, 65536));
    implementations.kernel_kgpu_state = () => { for (const call of calls) expect(call).toThrow(KernelReentrantEntryError); return 0; };
    (instance.exports.kernel_kgpu_state as () => void)();
    expect(snapshot).not.toHaveBeenCalled();
  });
  it('rejects wide/fractional numeric values before Wasm can truncate them', async () => {
    const { worker, implementations } = harness();
    for (const bad of [-1, 0x100000001, 1.5, NaN, Infinity]) {
      expect(worker.inspectMemoryGroup(bad)).toBe(-22);
    }
  });
  it('leaves optional admission unavailable under an unknown protocol', async () => {
    const { worker, implementations } = harness(); implementations.kernel_memory_group_protocol_version = () => P.version + 1;
    expect(worker.inspectMemoryGroup(23)).toBe(-95);
  });
});
