import { readFileSync } from 'node:fs';
import { expect, it, vi } from 'vitest';
import * as G from '../src/generated/program-extensions';
import { ABI_SYSCALLS, CHANNEL_STATUS_PENDING, CHANNEL_STATUS_COMPLETE, CH_STATUS, CH_SYSCALL, CH_RETURN, CH_REQUEST_FLAGS, CH_TOTAL_SIZE, ERRNO } from '../src/generated/abi';
import { WasmPosixKernel, getWasmPosixKernelRuntimeAccess } from '../src/kernel';
import { createCentralizedKernelWorkerTestDouble, CAPTURED_STDIO } from '../src/kernel-worker';
import { allocateKernelScratchRegion } from '../src/kernel-scratch';
import { resolveBinary } from '../src/binary-resolver';
import { VirtualPlatformIO } from '../src/vfs/vfs';
import { NodeTimeProvider } from '../src/vfs/time';
import { FixedTreeBackend } from './support/fixed-tree-backend';
import { retryKernelEntryResult } from '../src/kernel-entry-retry';
import { DeferredWorkerHandle } from '../src/deferred-worker-handle';
import { MockWorkerHandle } from '../src/worker-adapter';
import { GroupMemoryStorageRefusal } from '../src/group-memory-transport';
import type { GroupPlace } from '../src/group-place';
import { fixtureMemoryGroup } from './support/fixture-memory-group';
import { groupedFixture } from './support/grouped-fixture';

// The actual Rust kernel owns allocation and lifecycle here. The test-only
// bridge installs its exact gate/scratch on the host worker; no fake owner or
// copied allocator participates. SDK tests additionally run real guest Workers.
const program = groupedFixture(readFileSync(new URL('../../abi/program-fixtures/v56/echo.wasm', import.meta.url)));

async function harness() {
  const io = new VirtualPlatformIO([{ mountPoint: '/', backend: new FixedTreeBackend({ '/': { mode: 0o040755, ino: 1 } }) }], new NodeTimeProvider());
  const config = { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true };
  const kernel = new WasmPosixKernel(config, io);
  await kernel.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))));
  const access = getWasmPosixKernelRuntimeAccess(kernel), instance = access.instance()!;
  const scratch = allocateKernelScratchRegion(access.memory()!, instance.exports.kernel_alloc_scratch as (size: number) => number,
    CH_TOTAL_SIZE, 4, 'real kernel group host boundary', instance);
  const worker = createCentralizedKernelWorkerTestDouble({ config, io });
  worker.testAuthority.replaceKernelForScratchBoundaryTest(kernel);
  worker.testAuthority.initializeKernelForTest({ instance, gate: access.gate, mainScratch: scratch });
  // The kernel creates the group, and the process joins it before its image.
  const { group, join } = await fixtureMemoryGroup(worker,
    { name: 'boundary', memoryBytes: 512 * 65536, maximumProcesses: 8, maximumTasks: 16 });
  const pid = worker.createProcess(CAPTURED_STDIO);
  await join(pid);
  expect(worker.attachProgram(pid, { bytes: program, name: 'echo' })).toBeGreaterThanOrEqual(0);
  const reserve = () => worker.reserveGroupPlace(pid, 0, group, { maximumPages: 512, threads: 0 });
  return { kernel, access, instance, scratch, worker, group, pid, reserve };
}

/** One whose program could start now. */
async function started() {
  const h = await harness(), worker = h.worker as any;
  // No Worker comes, so nothing may listen to its channel.
  worker.usePolling = true;
  const place = await h.reserve(), { handle, launch, space } = place.open();
  h.worker.registerGroupProgram(handle, place.layout.channelOffset);
  worker.stopPolling(); worker.usePolling = false;
  const registration = worker.processes.get(h.pid);
  return { ...h, place, handle, launch, space, registration, channel: registration.channels[0], receipt: launch.expectation.receipt,
    /** What a program control does with a program whose Workers are gone. */
    async end(surely = true) {
      expect(h.worker.deactivateProcess(h.pid, space)).toBe(true);
      await h.worker.settleRetiredChannelListeners(h.pid, space);
      await place.release(surely);
    } };
}

function inspectBacking(h: Awaited<ReturnType<typeof harness>>) {
  const usage = h.worker.inspectMemoryGroupUsage(h.group);
  if (typeof usage === 'number') throw Error(`Inspection refused: errno ${-usage}`);
  if (!usage.backing) throw Error('Missing admitted backing');
  return usage.backing;
}

const EMPTY = { images: 0, replicas: 0, allocatedPages: 1, nativeObservers: 0 };

it('gives a program its place, and takes it back once', async () => {
  const h = await started();
  try {
    expect(h.space.byteLength).toBe(h.place.layout.initialPages * 65536);
    expect(h.registration.source).toBe(h.space);
    expect(h.place.memory).toBe(h.launch.envelope.memory);
    expect(inspectBacking(h)).toMatchObject({ images: 1, replicas: 1, exposedReplicas: 1 });
    await h.end();
    expect(inspectBacking(h)).toMatchObject(EMPTY);
    expect(() => h.space.readBytes(0, 1)).toThrow('retired');
    await h.place.release();
    expect(inspectBacking(h)).toMatchObject(EMPTY);
  } finally { h.scratch.revoke(); }
}, 30_000);

it('takes back a place that no program got', async () => {
  const h = await harness();
  try {
    const place = await h.reserve();
    expect(inspectBacking(h)).toMatchObject({ images: 1, exposedReplicas: 0 });
    await place.release();
    expect(inspectBacking(h)).toMatchObject(EMPTY);
  } finally { h.scratch.revoke(); }
}, 30_000);

it('never hands out pages again that a Worker may still use', async () => {
  const h = await started();
  try {
    const { allocatedPages } = inspectBacking(h);
    await h.end(false);
    expect(inspectBacking(h)).toMatchObject({ images: 1, quarantinedReplicas: 1, allocatedPages });
  } finally { h.scratch.revoke(); }
}, 30_000);

it('waits while another program of the group takes pages or waits', async () => {
  const h = await started();
  const words = new Int32Array(h.launch.envelope.memory.buffer);
  const busy = async (at: number, call: () => Promise<unknown>) => {
    const settled = vi.fn();
    expect(Atomics.compareExchange(words, at / 4, 0, 1)).toBe(0);
    const pending = call().finally(settled);
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(settled).not.toHaveBeenCalled();
    Atomics.store(words, at / 4, 0);
    return pending;
  };
  try {
    const other = h.worker.createProcess(CAPTURED_STDIO);
    expect(h.worker.launchJoinMemoryGroup(other, 'boundary')).toBeGreaterThanOrEqual(0);
    expect(h.worker.attachProgram(other, { bytes: program, name: 'echo' })).toBeGreaterThanOrEqual(0);
    const place = await busy(G.MEMORY_GROUP_CONTROL,
      () => h.worker.reserveGroupPlace(other, 0, h.group, { maximumPages: 512, threads: 0 })) as GroupPlace;
    expect(inspectBacking(h)).toMatchObject({ images: 2 });
    await busy(G.MEMORY_GROUP_CONTROL, () => place.release());
    await busy(G.MEMORY_GROUP_WAIT_HEADER, () => h.end());
    expect(inspectBacking(h)).toMatchObject(EMPTY);
  } finally { h.scratch.revoke(); }
}, 30_000);

it('balances a late channel observation refused by Rust without failing the kernel or releasing custody', async () => {
  const h = await started();
  const worker = h.worker as any;
  try {
    // Inject only the scalar refusal at the platform marshalling boundary.
    const before = inspectBacking(h);
    const refuse = vi.spyOn(h.registration.grouped.store, 'prepareChannelObservation')
      .mockImplementationOnce(() => { throw new GroupMemoryStorageRefusal(ERRNO.ESRCH); });
    expect(() => worker.listenOnChannel(h.channel)).not.toThrow();
    expect(refuse).toHaveBeenCalledOnce(); refuse.mockRestore();
    expect(worker.pendingChannelListenerCounts.get(h.channel) ?? 0).toBe(0);
    expect(worker.pendingChannelNativeObservations.size).toBe(0);
    expect(inspectBacking(h)).toEqual(before);
  } finally { h.scratch.revoke(); }
}, 30_000);

it.each(['group', 'pid', 'tid', 'serial', 'generation'] as const)('contains a foreign terminal %s without freeing the real Rust allocation', async key => {
  const h = await started(), source = h.space;
  try {
    const concrete = new MockWorkerHandle();
    h.worker.observeMemoryGroupReplicaWorker(h.handle, concrete, { terminationProvesQuiescence: false });
    const before = new Uint8Array(h.launch.envelope.memory.buffer, G.MEMORY_GROUP_BITMAP, G.MEMORY_GROUP_BITMAP_BYTES).slice();
    const forged = { ...h.receipt, [key]: typeof h.receipt[key] === 'bigint' ? h.receipt[key] as bigint ^ (1n << 40n) : Number(h.receipt[key]) + 1 };
    expect(() => concrete.simulateMessage({ type: 'memory_quiescent', pid: h.pid, memoryGroup: forged })).toThrow(/Wrong terminal/);
    expect(() => inspectBacking(h)).toThrow();
    expect(() => source.readBytes(0, 1)).toThrow('retired');
    // Fatal containment makes inspection unavailable. Read only the retained
    // test-owned backing to prove its allocation bits were not returned.
    expect(new Uint8Array(h.launch.envelope.memory.buffer, G.MEMORY_GROUP_BITMAP, G.MEMORY_GROUP_BITMAP_BYTES)).toEqual(before);
  } finally { h.scratch.revoke(); }
}, 30_000);

it.each([true, false])('accepts only the bound Worker fence or a concrete Node join (joins=%s)', async joins => {
  const h = await started();
  try {
    const concrete = new MockWorkerHandle(), other = new MockWorkerHandle();
    h.worker.observeMemoryGroupReplicaWorker(h.handle, concrete, { terminationProvesQuiescence: joins });
    const before = inspectBacking(h)!.allocatedPages;
    const fence = { type: 'memory_quiescent', pid: h.pid, memoryGroup: h.receipt };
    other.simulateMessage(fence);
    concrete.simulateMessage({ type: 'exit', pid: h.pid, status: 23 });
    expect(inspectBacking(h)).toMatchObject({ exposedReplicas: 1, allocatedPages: before });
    concrete.simulateExit(0);
    expect(inspectBacking(h)!.exposedReplicas).toBe(joins ? 0 : 1);
    concrete.simulateMessage(fence);
    concrete.simulateMessage(fence); concrete.simulateExit(0);
    await h.worker.waitForMemoryGroupReplicaQuiescence(h.handle);
    expect(inspectBacking(h)).toMatchObject({ exposedReplicas: 0, allocatedPages: before });
  } finally { h.scratch.revoke(); }
}, 30_000);

it.each([true, false])('knows that a Worker which the engine refused is absent (joins=%s)', async joins => {
  const h = await started();
  try {
    const concrete = new DeferredWorkerHandle(() => { throw Error('no room for a Worker'); });
    h.worker.observeMemoryGroupReplicaWorker(h.handle, concrete, { terminationProvesQuiescence: joins });
    expect(() => concrete.start()).toThrow('no room for a Worker');
    await concrete.terminate();
    expect(h.worker.sealMemoryGroupReplicaWorkerAbsence(h.handle, concrete)).toBe(true);
  } finally { h.scratch.revoke(); }
}, 30_000);

it('returns scalar diagnostics and refuses actual allocator contention without blocking admission inspection', async () => {
  const h = await started();
  try {
    const before = h.worker.inspectMemoryGroupUsage(h.group);
    if (typeof before === 'number') throw Error(`Inspection refused: ${before}`);
    expect(Object.values(before.backing!).every(value => typeof value === 'number')).toBe(true);
    expect(Object.isFrozen(before) && Object.isFrozen(before.backing)).toBe(true);
    const lock = new Int32Array(h.launch.envelope.memory.buffer, G.MEMORY_GROUP_CONTROL, 1);
    expect(Atomics.compareExchange(lock, 0, 0, 1)).toBe(0);
    try {
      expect(h.worker.inspectMemoryGroupUsage(h.group)).toBe(-11);
      expect(h.worker.inspectMemoryGroup(h.group)).toMatchObject({ group: h.group, tasks: 1 });
      expect(Atomics.load(lock, 0)).toBe(1);
    } finally { Atomics.store(lock, 0, 0); Atomics.notify(lock, 0); }
    expect(h.worker.inspectMemoryGroupUsage(h.group)).toEqual(before);
  } finally { h.scratch.revoke(); }
}, 30_000);

for (const wake of ['notify', 'timeout'] as const) {
  it(`publishes a real Rust-owned completion after notification queue ${wake}`, async () => {
    const h = await started(), worker = h.worker as any, at = h.place.layout.channelOffset;
    const queue = new Int32Array(h.launch.envelope.memory.buffer, G.MEMORY_GROUP_WAIT_HEADER, 1);
    try {
      const { channel } = h;
      const { source } = channel;
      source.atomicStoreI32(at + CH_SYSCALL, ABI_SYSCALLS.Getpid);
      source.atomicStoreI32(at + CH_REQUEST_FLAGS, 0);
      source.atomicStoreI32(at + CH_STATUS, CHANNEL_STATUS_PENDING);
      Atomics.store(queue, 0, 1);
      await retryKernelEntryResult(() => worker.handleSyscall(channel));
      expect(source.atomicLoadI32(at + CH_STATUS)).toBe(CHANNEL_STATUS_PENDING);
      expect(await retryKernelEntryResult(() => inspectBacking(h))).toMatchObject({ pendingCompletions: 1, nativeObservers: 1 });
      Atomics.store(queue, 0, 0);
      if (wake === 'notify') Atomics.notify(queue, 0);
      await expect.poll(() => source.atomicLoadI32(at + CH_STATUS)).toBe(CHANNEL_STATUS_COMPLETE);
      expect(source.atomicLoadI32(at + CH_RETURN)).toBe(h.pid);
      await expect.poll(async () => (await retryKernelEntryResult(() => inspectBacking(h))).pendingCompletions).toBe(0);
      // The kernel worker listens for the program's next call.
      expect(await retryKernelEntryResult(() => inspectBacking(h))).toMatchObject({ nativeObservers: 1 });
      await retryKernelEntryResult(() => h.end());
      expect(inspectBacking(h)).toMatchObject(EMPTY);
    } finally {
      Atomics.store(queue, 0, 0); Atomics.notify(queue, 0);
      h.scratch.revoke();
    }
  }, 30_000);
}
