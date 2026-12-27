import type { CentralizedThreadInitMessage } from '../src/worker-protocol';
import { WasmModuleCache } from '../src/wasm-module-cache';
import { GROUPED_WORKER_EXTENSIONS } from '../src/program-extensions';
import { describe, expect, it, vi } from 'vitest';
import { groupMemoryLayout } from './support/group-memory-layout';
import { GroupedWorkerRuntime } from '../src/grouped-worker-runtime';
import { openWorkerInitialization } from '../src/grouped-worker-initialization';
import { centralizedWorkerMain, centralizedThreadWorkerMain } from '../src/worker-main';
import { runWithProcessWorkerQuiescence } from '../src/worker-quiescence';
import { describeWasmArtifactPolicyFailures } from '../src/constants';
import * as G from '../src/generated/program-extensions';
const P = 65536;
function fixture() {
  const receipt = { group: 7, pid: 100, tid: 100, serial: (1n << 55n) + 1n, generation: (1n << 54n) + 3n };
  const { handle, launch, owner, memory, close } = groupMemoryLayout({ receipt });
  const init = { type: 'centralized_init' as const, pid: 100, programBytes: new SharedArrayBuffer(0), channelOffset: 4096, secureExec: false };
  return { handle, launch, owner, expected: launch.expectation, init, memory, close };
}
/** One of a thread. `message` is what its Worker gets first. */
function threadFixture() {
  const receipt = { group: 7, pid: 100, tid: 101, serial: (1n << 55n) + 1n, generation: (1n << 54n) + 3n };
  const { handle, launch, owner, memory, close } = groupMemoryLayout({ receipt });
  const message = { type: 'centralized_thread_init', pid: 100, tid: 101, programBytes: new SharedArrayBuffer(0),
    processChannelOffset: 4096, channelOffset: 8192, secureExec: false, fnPtr: 0, argPtr: 0,
    stackPtr: 32768, tlsPtr: 0, ctidPtr: 0, tls: { offset: 16384, byteLength: 16384 },
    grouped: launch } as unknown as CentralizedThreadInitMessage;
  return { handle, launch, owner, expected: launch.expectation, message, memory, close };
}
function leb(value: number): number[] { const out: number[] = []; do { const byte = value & 127; value >>>= 7; out.push(byte | (value ? 128 : 0)); } while (value); return out; }
const text = (value: string): number[] => { const bytes = [...new TextEncoder().encode(value)]; return [...leb(bytes.length), ...bytes]; };
function artifact(patch: object = {}, start = false): ArrayBuffer {
  const metadata = { version: 3, layout: 3, threadAttach: 2, cooperativeStop: 3, executionBarrier: 1, orderedWaitQueue: 2, kernelGrowth: 1,
    initialPages: 1, maximumPages: 16, accessProfile: 'outlined', sourceSha256: '0'.repeat(64), helpersSha256: '1'.repeat(64), ...patch };
  const bytes = [0,97,115,109,1,0,0,0];
  const section = (id: number, body: number[]) => bytes.push(id, ...leb(body.length), ...body);
  section(1, [start ? 2 : 1,0x60,1,0x7f,1,0x7f,...(start ? [0x60,0,0] : [])]);
  section(2, [2,...text(G.MEMORY_GROUP_MODULE),...text('memory'),2,3,1,32,
    ...text(G.MEMORY_GROUP_GROWTH_MODULE),...text(G.MEMORY_GROUP_GROWTH_IMPORT),0,0]);
  if (start) { section(3,[1,1]); section(8,[1]); section(10,[1,2,0,0x0b]); }
  section(0,[...text(G.MEMORY_GROUP_SECTION), ...new TextEncoder().encode(JSON.stringify(metadata))]);
  return Uint8Array.from(bytes).buffer;
}
describe('normal grouped Worker initialization', () => {
  it('leaves the first message of any other program as it is', () => {
    const init = { type: 'centralized_init' };
    const result = openWorkerInitialization(init);
    expect(result.init).toBe(init); expect(result.grouped).toBeUndefined();
  });
  it('finds the memory of a thread with its place', () => {
    const f = threadFixture(), received = openWorkerInitialization(f.message);
    expect(received.init!.memory).toBe(f.launch.envelope.memory);
    expect(received.init).not.toHaveProperty('grouped');
    expect(received.grouped!.descriptor.receipt).toEqual(f.expected.receipt);
    received.grouped!.detach(); f.close();
  });
  it('acknowledges an exact pre-execution stop without guest storage', async () => {
    const f = threadFixture(), { launch, expected } = f;
    Atomics.store(new Int32Array(launch.envelope.memory.buffer,
      expected.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0, 0);
    const received = openWorkerInitialization(f.message);
    expect(received.stopped).toEqual(expected.receipt);
    expect(received.grouped).toBeUndefined(); expect(received.init).toBeUndefined();
    const events: unknown[] = [];
    await runWithProcessWorkerQuiescence({ postMessage: message => events.push(message), close: () => events.push('closed') },
      { pid: expected.receipt.pid, tid: 101, memoryGroup: received.stopped }, async () => {}, () => {});
    expect(events).toEqual([{ type: 'memory_quiescent', pid: 100, tid: 101, memoryGroup: expected.receipt }, 'closed']);
    f.close();
  });
  it.each(['serial', 'generation', 'pid', 'root', 'run'])('refuses a stopped launch with mismatched %s', field => {
    const f = threadFixture();
    const view = new DataView(f.launch.envelope.memory.buffer, f.expected.replica, G.MEMORY_GROUP_REPLICA_BYTES);
    view.setUint32(G.MEMORY_GROUP_REPLICA_RUN, field === 'run' ? 2 : 0, true);
    if (field === 'serial') view.setBigUint64(G.MEMORY_GROUP_REPLICA_SERIAL, f.expected.receipt.serial + 1n, true);
    if (field === 'generation') view.setBigUint64(G.MEMORY_GROUP_REPLICA_GENERATION, f.expected.receipt.generation + 1n, true);
    if (field === 'pid') view.setUint32(G.MEMORY_GROUP_REPLICA_PID, 101, true);
    if (field === 'root') view.setUint32(G.MEMORY_GROUP_REPLICA_ROOT, f.expected.root + P, true);
    expect(() => openWorkerInitialization(f.message)).toThrow();
    f.close();
  });
  it('does not run the accessors of what it got', () => {
    const f = threadFixture(), get = vi.fn();
    const grouped = { envelope: f.launch.envelope, expectation: { ...f.expected, get receipt() { get(); return f.expected.receipt; } } };
    expect(() => openWorkerInitialization({ ...f.message, grouped })).toThrow('accessors');
    expect(get).not.toHaveBeenCalled(); f.close();
  });
  it.each(['pid', 'tid', 'memory'] as const)('refuses a thread with another %s than its place', field => {
    const f = threadFixture();
    const message = { ...f.message, [field]: field === 'memory' ? f.launch.envelope.memory : 99 };
    expect(() => openWorkerInitialization(message)).toThrow('disagrees');
    f.close();
  });
  it.each([{ layout: 2 }, { threadAttach: 1 }, { maximumPages: 1 }, { accessProfile: 'research' }])('refuses incompatible executable metadata %j', patch => {
    const f = fixture(), runtime = new GroupedWorkerRuntime(f.launch.envelope, f.owner), bytes = artifact(patch);
    expect(() => runtime.validate(new WebAssembly.Module(bytes), bytes, 100, 100)).toThrow('Incompatible');
    runtime.detach(); f.close();
  });
  it('gives a thread the shared image and its compiled module', async () => {
    // Across a real message boundary: the Worker must receive the kernel's one
    // image, not a copy, and still recognize the module paired with it. A miss
    // here makes every Worker of a group compile the whole program again.
    const f = threadFixture(), cache = new WasmModuleCache(), { port1, port2 } = new MessageChannel();
    const image = cache.sharedProgramImage(artifact());
    const programModule = await cache.threadModule(image, () => artifact({ sourceSha256: '2'.repeat(64) }));
    try {
      port1.postMessage({ ...f.message, programBytes: image, programModule });
      const message = await new Promise(resolve => port2.once('message', resolve));
      const { init: received, grouped } = openWorkerInitialization(message);
      const bytes = received!.programBytes;
      expect(bytes).toBeInstanceOf(SharedArrayBuffer);
      new Uint8Array(image)[image.byteLength - 1]! ^= 0xff;
      expect(new Uint8Array(bytes).at(-1)).toBe(new Uint8Array(image).at(-1));
      new Uint8Array(image)[image.byteLength - 1]! ^= 0xff;
      const module = grouped!.takePreparedProgram(bytes);
      expect(module).toBeInstanceOf(WebAssembly.Module);
      const metadata = new TextDecoder().decode(WebAssembly.Module.customSections(module!, G.MEMORY_GROUP_SECTION)[0]);
      expect(metadata.includes('2'.repeat(64))).toBe(true);
      grouped!.detach();
    } finally { port1.close(); port2.close(); cache.clear(); f.close(); }
  });
  it('refuses a start section before binding controls or executing Wasm', () => {
    const f = fixture(), runtime = new GroupedWorkerRuntime(f.launch.envelope, f.owner), bytes = artifact({}, true);
    expect(() => runtime.validate(new WebAssembly.Module(bytes), bytes, 100, 100)).toThrow('defer its start');
    runtime.detach(); f.close();
  });
  it('rejects an original thread start before constructor patching can hide it', async () => {
    const f = fixture(), task = { ...f.expected.receipt, tid: 101, serial: f.expected.receipt.serial + 1n };
    const { launch, owner } = groupMemoryLayout({ receipt: task, memory: f.memory, replicaPage: 5 });
    const runtime = new GroupedWorkerRuntime(launch.envelope, owner), events: any[] = [];
    await centralizedThreadWorkerMain({ postMessage: (message: unknown) => events.push(message) } as any, {
      type: 'centralized_thread_init', pid: 100, tid: 101, memory: runtime.memory, programBytes: artifact({}, true),
      processChannelOffset: 4096, channelOffset: 8192, secureExec: false, fnPtr: 0, argPtr: 0,
      stackPtr: 32768, tlsPtr: 0, ctidPtr: 0, tls: { offset: 16384, byteLength: 16384 },
    }, runtime);
    expect(events).toHaveLength(1); expect(events[0].type).toBe('error');
    expect(events[0].message).toContain('defer its start'); runtime.detach(); f.close();
  });
  it('keeps ordinary artifact refusal and admits only the explicit grouped extension policy', () => {
    const bytes = artifact();
    expect(describeWasmArtifactPolicyFailures(bytes).join(' ')).toContain('unsupported required program extension');
    expect(describeWasmArtifactPolicyFailures(bytes, { supportedProgramExtensions: GROUPED_WORKER_EXTENSIONS })).toEqual([]);
  });
  it('revokes storage before publishing an exact grouped terminal fence', async () => {
    const f = fixture(), runtime = new GroupedWorkerRuntime(f.launch.envelope, f.owner), events: any[] = [];
    await runWithProcessWorkerQuiescence({ postMessage: message => {
      expect(() => runtime.source.readBytes(0, 1)).toThrow(); events.push(message);
    }, close: () => events.push('close') }, { pid: 100, memoryGroup: f.expected.receipt }, async () => runtime.detach(), () => {});
    expect(events).toEqual([{ type: 'memory_quiescent', pid: 100, memoryGroup: f.expected.receipt }, 'close']); f.close();
  });
  it('unwinds a source access after the kernel stops its replica, and faults on another image', () => {
    const f = fixture(), runtime = new GroupedWorkerRuntime(f.launch.envelope, f.owner);
    const control = new DataView(runtime.memory.buffer, f.expected.replica, G.MEMORY_GROUP_REPLICA_BYTES);
    control.setBigUint64(G.MEMORY_GROUP_REPLICA_SERIAL, f.expected.receipt.serial + 1n, true);
    expect(() => runtime.source.readBytes(0, 1)).toThrow('belongs to a different image');
    control.setBigUint64(G.MEMORY_GROUP_REPLICA_SERIAL, f.expected.receipt.serial, true);
    // Rust's stop (RUN=0) can land inside any host import. It unwinds the
    // Worker as a Wasm trap, which import classification counts as the stop.
    Atomics.store(new Int32Array(runtime.memory.buffer, f.expected.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0, 0);
    expect(runtime.stopRequested).toBe(true);
    expect(() => runtime.source.readBytes(0, 1)).toThrow(WebAssembly.RuntimeError);
    runtime.detach(); f.close();
  });
  it.each([false, true])('handles stop winning during a retirement-marker read (stop=%s)', async stopped => {
    const f = fixture(), runtime = new GroupedWorkerRuntime(f.launch.envelope, f.owner);
    const failure = Error('marker storage revoked');
    vi.spyOn(runtime.source, 'readBytes').mockImplementation(() => {
      if (stopped) Atomics.store(new Int32Array(runtime.memory.buffer,
        f.expected.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0, 0);
      throw failure;
    });
    const post = vi.fn();
    const running = centralizedWorkerMain({ postMessage: post } as any,
      { ...f.init, memory: runtime.memory } as any, runtime);
    if (stopped) { await running; expect(post).not.toHaveBeenCalled(); }
    else await expect(running).rejects.toBe(failure);
    runtime.detach(); f.close();
  });
});
