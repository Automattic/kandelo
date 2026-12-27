import { WasmModuleCache } from '../src/wasm-module-cache';
import { expect, it, vi } from 'vitest';
import { GroupedWorkerObjects } from '../src/grouped-worker-objects';
import { createGroupedWorkerCancellation, receiveGroupedWorkerInitialization, type GroupedWorkerInit } from '../src/grouped-worker-initialization';
import { DeferredWorkerHandle } from '../src/deferred-worker-handle';
import { ForkExternrefProcessOwner } from '../src/fork-externref-process-owner';
import { ForkHostImportOwnerRuntime } from '../src/fork-host-import-runtime';
import { MockWorkerAdapter } from '../src/worker-adapter';
import { groupMemoryLayout } from './support/group-memory-layout';

function objects(constructorFails = false) {
  const receipt = { group: 7, pid: 100, tid: 101, serial: (1n << 55n) + 3n, generation: 7n };
  const fixture = groupMemoryLayout({ receipt });
  const owner = new ForkExternrefProcessOwner(), generation = owner.startGeneration(100);
  const adapter = new MockWorkerAdapter();
  if (constructorFails) vi.spyOn(adapter, 'createWorker').mockImplementation(() => { throw Error('uncertain constructor'); });
  const execution = new GroupedWorkerObjects(fixture.handle, receipt, generation,
    { adapter, launch: () => fixture.launch });
  const endpoint = new ForkHostImportOwnerRuntime(owner).createWorker({pid: 100, generationId: generation.id, authorizeSender: () => {}});
  const close = vi.spyOn(endpoint, 'close'), cleanup = vi.fn(); execution.attach(endpoint, cleanup);
  return { execution, fixture, receipt, worker: execution.worker, owner, close, cleanup, adapter };
}

it('disposes kernel-selected objects once and keeps the generation of the program', () => {
  const h = objects();
  // The real kernel authorization is exercised by native and real-kernel
  // tests; this test covers execution of the mechanical disposal callback.
  h.execution.disposeReferences(); h.execution.disposeReferences();
  expect(h.worker.start()).toBe(false);
  expect(h.execution.executionAbsent).toBe(true);
  expect(h.cleanup).toHaveBeenCalledTimes(1); expect(h.close).toHaveBeenCalledTimes(1);
  expect(() => h.owner.startGeneration(100)).toThrow(/live generation/);
  h.fixture.close();
});
it('executes termination without releasing references', async () => {
  const h = objects(); h.worker.start(); await h.execution.contain();
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(true);
  expect(h.close).not.toHaveBeenCalled();
  h.fixture.close();
});
it('does not turn a constructor exception into absence or a Node join', async () => {
  const h = objects(true);
  expect(() => h.worker.start()).toThrow(/constructor/);
  expect(h.execution.constructorUncertain).toBe(true);
  await h.execution.contain();
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(false); expect(h.execution.executionAbsent).toBe(false);
  expect(h.close).not.toHaveBeenCalled();
  expect(() => h.owner.startGeneration(100)).toThrow(/live generation/); h.fixture.close();
});

it('observes readiness from construction and delivers only to the exact started Worker', async () => {
  const h = objects();
  const init = { type: 'centralized_thread_init', pid: 100, tid: 101, programBytes: new SharedArrayBuffer(0), channelOffset: 4096, secureExec: false } as unknown as GroupedWorkerInit;
  expect(() => h.execution.deliverLaunch(init, new WasmModuleCache())).toThrow('lost its exact Worker');
  expect(h.worker.start()).toBe(true);
  const native = h.adapter.lastWorker!;
  let receiveLaunch!: (value: unknown) => void;
  const initialized = receiveGroupedWorkerInitialization(h.adapter.lastWorkerData,
    () => new Promise(resolve => { receiveLaunch = resolve; }), ready => native.simulateMessage(ready));
  expect(native.sentMessages).toHaveLength(0);
  await h.execution.waitReady();
  h.execution.deliverLaunch(init, new WasmModuleCache());
  expect(native.sentMessages).toHaveLength(1);
  receiveLaunch(native.sentMessages[0]);
  const result = await initialized;
  expect(result.init?.memory).toBe(h.fixture.memory);
  result.grouped?.detach();
  expect(() => h.execution.deliverLaunch(init, new WasmModuleCache())).toThrow('lost its exact Worker');
  expect(native.sentMessages).toHaveLength(1);
  await h.execution.contain();
  h.execution.disposeReferences();
  h.fixture.close();
});

it('refuses a pending memory delivery after native termination', async () => {
  const h = objects();
  const init = { type: 'centralized_thread_init', pid: 100, tid: 101, programBytes: new SharedArrayBuffer(0), channelOffset: 4096, secureExec: false } as unknown as GroupedWorkerInit;
  h.worker.start();
  await h.execution.contain();
  expect(() => h.execution.deliverLaunch(init, new WasmModuleCache())).toThrow('lost its exact Worker');
  expect(h.adapter.lastWorker?.sentMessages).toHaveLength(0);
  h.execution.disposeReferences();
  h.fixture.close();
});

it('cancels the pending readiness observation when its references are disposed', async () => {
  const h = objects();
  expect(h.worker.start()).toBe(true);
  const native = h.adapter.lastWorker!, off = vi.spyOn(native, 'off');
  const ready = h.execution.waitReady();
  h.execution.disposeReferences();
  await expect(ready).rejects.toThrow('disposed grouped Worker readiness');
  expect(off.mock.calls.map(([event]) => event)).toEqual(['message', 'error', 'exit']);
  expect(h.execution.quiescent).toBe(false);
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(false);
  h.fixture.close();
});
it('binds terminal observations to the exact receipt', () => {
  const h = objects(); h.worker.start();
  const message = {pid: 100, tid: 101, memoryGroup: h.receipt};
  expect(() => h.execution.acceptQuiescence({...message, pid: 101})).toThrow(/Worker/);
  expect(() => h.execution.acceptQuiescence({...message, memoryGroup:{...h.receipt, serial: 3n}})).toThrow(/receipt/);
  expect(h.execution.quiescent).toBe(false);
  h.execution.acceptQuiescence(message); expect(h.execution.quiescent).toBe(true);
  expect(h.close).not.toHaveBeenCalled(); h.fixture.close();
});
it('keeps terminal observation and reference disposal separate from native termination', async () => {
  const h = objects(); h.worker.start();
  h.execution.acceptQuiescence({pid: 100, tid: 101, memoryGroup: h.receipt});
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(false);
  h.execution.disposeReferences();
  expect(h.execution.referencesDisposed).toBe(true);
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(false);
  await h.execution.contain();
  expect(DeferredWorkerHandle.hasCompletedBackingTermination(h.worker)).toBe(true);
  h.fixture.close();
});

it('retires a prepared Worker over its initialization channel only before launch', async () => {
  const init = { type: 'centralized_thread_init', pid: 100, tid: 101, programBytes: new SharedArrayBuffer(0), channelOffset: 4096, secureExec: false } as unknown as GroupedWorkerInit;
  const prepared = objects();
  prepared.execution.cancelPreparedWorker();
  expect(prepared.worker.start()).toBe(true);
  const native = prepared.adapter.lastWorker!;
  prepared.execution.cancelPreparedWorker();
  expect(native.sentMessages).toEqual([createGroupedWorkerCancellation(prepared.receipt)]);
  await prepared.execution.contain(); prepared.execution.disposeReferences(); prepared.fixture.close();

  const launched = objects();
  launched.worker.start();
  const launchedNative = launched.adapter.lastWorker!;
  launched.execution.deliverLaunch(init, new WasmModuleCache());
  launched.execution.cancelPreparedWorker();
  expect(launchedNative.sentMessages).toHaveLength(1);
  expect(launchedNative.sentMessages[0]).not.toEqual(createGroupedWorkerCancellation(launched.receipt));
  await launched.execution.contain(); launched.execution.disposeReferences(); launched.fixture.close();
});
