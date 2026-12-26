// Disposable dedicated kernel Worker for host/test/kgpu-host.test.ts.
//
// WHY a Worker of its own: the kernel worker must run off the main thread,
// and each scenario needs a memory-group launch and direct inspection of the
// kgpu device (pinned frames, images, the GPU host's status) that
// NodeKernelHost hides behind its worker protocol. The GPU worker is the
// real one (src/kgpu/gpu-worker-node.ts) with the real executor module; only
// its WebGL 2 context is a test double, supplied the way an embedder
// supplies a factory. Scenarios that must catch work in flight hold the GPU
// worker's init message, so drained records wait in the ring, and may kill
// the worker behind the GPU host's back, as a crash would.
// Results are owned scalars and copied strings, never a guest Memory.
import { parentPort, workerData } from 'node:worker_threads';
import { readFileSync } from 'node:fs';
import { CentralizedKernelWorker, CAPTURED_STDIO } from '../../src/kernel-worker';
import { GroupedSessionRuntime } from '../../src/grouped-session-runtime';
import { fixtureMemoryGroup } from '../support/fixture-memory-group';
import { retryKernelEntryResult as retry } from '../../src/kernel-entry-retry';
import { NodePlatformIO } from '../../src/vfs/host-directories';
import { configureRootfsOverlayFromImage } from '../../src/process-lifecycle';
import { createClosedLazyAssetFetcher } from '../../src/vfs/closed-lazy-assets';
import { imageReadFromContainer } from '../../src/vfs/rootfs-lazy-archives';
import { NodeWorkerAdapter, type WorkerHandle } from '../../src/worker-adapter';
import { createNodeGpuWorker, nodeKgpuConfig } from '../../src/kgpu-node';
import { createNodeForkResumeServiceWorker } from '../../src/fork-resume-service-node';

const { scenario, renderer } = workerData as { scenario: string; renderer: 'webgl2' | 'null' };
/** The image path the scenarios launch; `run` and `run-crash` launch
 * another kgpu program (host/test/kgpu-gl-link.test.ts, the EGL cases of
 * host/test/kgpu-host.test.ts) with no arguments. */
const program: string = workerData.program ?? '/bin/kgpu-host';
const hold = ['exit', 'crash-exit', 'crash-wait', 'lose', 'run-crash', 'zombie', 'robust-crash', 'bo-crash', 'restart-timeout',
  'restart-signal'].includes(scenario);
/** The `display-down` scenario (slice 5 Task 8a) kills every GPU worker
 * the kernel starts, so it keeps each one. */
const workers: WorkerHandle[] = [];
/** Scenarios that show the device down after a reset hold the restarted
 * worker too: the kernel restarts the device 100 ms after a reset (ruling
 * G6), and the renderer is set only once that worker is ready, so holding
 * its init keeps the down state observable for as long as the case needs.
 * `zombie` holds it so that a completion in its window can only be the
 * zombie's: every machine is a display machine, and a restarted worker's
 * vblanks complete on their own. */
const holdRestart = ['crash-exit', 'lose', 'restart-timeout', 'restart-signal', 'zombie'].includes(scenario);
/** The `zombie` scenario's first GPU worker outlives `terminate()`, as a
 * browser worker can (R21/R22): terminating it only resolves, and `crash`
 * raises an error event the GPU host sees as the worker failing. */
const zombie = scenario === 'zombie';
/** The `lose` scenario's first GPU worker loads the double in its
 * lose-on-first-clear mode, so the renderer is lost mid-submission. */
const loseFirst = scenario === 'lose';

/** The first GPU worker of a holding scenario: its init message is held
 * until `release`, and `kill` terminates it without the GPU host asking. */
let held: { release(): void; kill(): Promise<number>; crash(): void } | undefined;
/** The restarted worker of a `holdRestart` scenario, held the same way. */
let heldRestart: { release(): void } | undefined;
function createGpuWorker(): WorkerHandle {
  const real = createNodeGpuWorker();
  workers.push(real);
  if (holdRestart && held && !heldRestart) {
    let queue: [unknown, Transferable[] | undefined][] | null = [];
    heldRestart = { release() { const q = queue!; queue = null; for (const [m, t] of q) real.postMessage(m, t); } };
    return {
      postMessage(message: unknown, transfer?: Transferable[]) { if (queue) queue.push([message, transfer]); else real.postMessage(message, transfer); },
      on: ((event: string, handler: (...args: any[]) => void) => real.on(event as 'exit', handler)) as WorkerHandle['on'],
      off: ((event: string, handler: (...args: any[]) => void) => real.off(event as 'exit', handler)) as WorkerHandle['off'],
      terminate: () => real.terminate(),
    };
  }
  if (!hold || held) return real;
  // `robust-crash` keeps only the kill handle: its worker must run the
  // eglInitialize probe, so its init is not held.
  let queue: [unknown, Transferable[] | undefined][] | null = ['robust-crash', 'bo-crash'].includes(scenario) ? null : [];
  const rewrite = (message: unknown) => {
    const init = message as { webgl2Factory?: string };
    if (loseFirst && typeof init?.webgl2Factory === 'string') init.webgl2Factory += '?lose=first-clear';
    return message;
  };
  const errors: ((error: Error) => void)[] = [];
  held = {
    release() { const q = queue!; queue = null; for (const [m, t] of q) real.postMessage(m, t); },
    kill: () => real.terminate(),
    crash() { for (const handler of errors) handler(new Error('zombie test crash')); },
  };
  return {
    postMessage(message: unknown, transfer?: Transferable[]) { message = rewrite(message); if (queue) queue.push([message, transfer]); else real.postMessage(message, transfer); },
    on: ((event: string, handler: (...args: any[]) => void) => {
      if (event === 'error') errors.push(handler);
      real.on(event as 'exit', handler);
    }) as WorkerHandle['on'],
    off: ((event: string, handler: (...args: any[]) => void) => real.off(event as 'exit', handler)) as WorkerHandle['off'],
    // A zombie's termination resolves while the worker keeps running.
    terminate: () => (zombie ? Promise.resolve(1) : real.terminate()),
  };
}

async function execute() {
  let session!: GroupedSessionRuntime;
  let fatal: string | undefined;
  const stdout = new Map<number, string>(); let stderr = '';
  const diagnostics: string[] = [];
  /** The device states the GPU host reported, each with its time. */
  const deviceStates: Record<string, unknown>[] = [];
  const exits = new Map<number, (code: number) => void>();
  // The Node kernel worker's own configuration, with the factory standing
  // in for the embedder's and the GPU worker wrapped for holding.
  // `workerData.sink` (slice 5 Task 8b): the display port's far end
  // counts the frames relayed to it, and acknowledges each ('ack') or none
  // ('never-ack'); without it the machine has no display port.
  const sinkFrames: { sequence: number; width: number; bitmap: boolean; height?: number; mode?: number[];
    viewport?: number[] }[] = [];
  let displayPort: MessagePort | undefined;
  if (workerData.sink === 'ack' || workerData.sink === 'never-ack') {
    const channel = new MessageChannel();
    displayPort = channel.port1 as unknown as MessagePort;
    channel.port2.on('message', (m: { sequence: number; width: number; height: number; bitmap: unknown;
      mode: number[]; viewport: number[] }) => {
      sinkFrames.push({ sequence: m.sequence, width: m.width, bitmap: m.bitmap !== null,
        ...(workerData.displaySize ? { height: m.height, mode: m.mode, viewport: m.viewport } : {}) });
      if (workerData.sink === 'ack') channel.port2.postMessage({ type: 'frame-ack', sequence: m.sequence });
    });
    channel.port2.unref();
  }
  const kgpu = { ...nodeKgpuConfig(renderer === 'webgl2' ? workerData.webgl2Factory : undefined, displayPort),
    createWorker: createGpuWorker,
    // `run-display-novblank`: the GPU worker sends no vblanks, so a flip
    // and its out-fence stay pending (slice 5 Task 7 review M6).
    ...(scenario === 'run-display-novblank' ? { testHooks: { stopVblanks: true } }
      : workerData.testHooks ? { testHooks: workerData.testHooks } : {}) };
  const kernel = new CentralizedKernelWorker({
    maxWorkers: 16, dataBufferSize: 65536, useSharedMemory: true, kernelMaxPages: 1024, kgpu,
    // The programs that fork resume on demand, as SDK programs do by default.
    forkResumeServiceWorker: createNodeForkResumeServiceWorker,
  }, new NodePlatformIO(), {
    onExit: (pid, code) => { session.exit(pid, code); }, onGroupedFork: r => session.fork(r), onGroupedClone: r => session.clone(r),
    onGroupedExec: r => session.exec(r), onThreadExit: (pid, tid) => session.threadExit(pid, tid),
    onKernelFatal: e => { fatal = e.message; }, onHostDiagnostic: e => diagnostics.push(JSON.stringify(e)),
    onGpuDeviceState: state => deviceStates.push({ ...state, ms: Math.round(performance.now()) }),
  });
  const image: Uint8Array = readFileSync(workerData.image);
  const finishRootfs = configureRootfsOverlayFromImage(kernel, {
    imageLength: image.byteLength, imageRead: imageReadFromContainer(image),
    foreignPrefixes: [], nosuid: false, lazyFetcher: createClosedLazyAssetFetcher([]),
  });
  note('init');
  await kernel.init(Uint8Array.from(readFileSync(workerData.kernel)).buffer);
  finishRootfs();
  kernel.setProcessOutputCallbacks({
    onStdout: (pid, b) => stdout.set(pid, (stdout.get(pid) ?? '') + new TextDecoder().decode(b)),
    onStderr: (_pid, b) => { stderr += new TextDecoder().decode(b); },
  });
  session = new GroupedSessionRuntime(kernel, new NodeWorkerAdapter(), true,
    (pid, code) => exits.get(pid)?.(code), (_pid, error) => diagnostics.push(error.message));
  // The group the GPU serves, for every program a scenario starts.
  const { group, join } = await fixtureMemoryGroup(kernel,
    { name: 'display', memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16, gpu: true });

  const sleep = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));
  const lines = (pid: number, prefix: string) => (stdout.get(pid) ?? '').split('\n')
    .filter(line => line.startsWith(prefix + ' ')).map(line => line.split(' ').slice(1).map(Number));
  const waitFor = async (pid: number, prefix: string) => {
    for (const deadline = Date.now() + 60_000; lines(pid, prefix).length === 0;) {
      if (fatal || Date.now() > deadline) throw Error(`no "${prefix}" line from ${pid}: ${fatal ?? ''} stdout=${stdout.get(pid)} stderr=${stderr}`);
      await sleep(5);
    }
    return lines(pid, prefix)[0]!;
  };
  /** Launch `program` grouped; `exited` settles when its exit publishes. */
  const launch = (...args: string[]) => launchPath(program, ...args);
  const launchPath = async (program: string, ...args: string[]) => {
    const pid = await retry(() => kernel.createProcess(CAPTURED_STDIO));
    if (args[0] === 'lose' || scenario === 'bo-crash') await retry(() => kernel.installHostStdinPipe(pid));
    let done = false;
    const exited = new Promise<number>(resolve => exits.set(pid, code => { done = true; resolve(code); }));
    await join(pid);
    const launched = await kernel.launchInitialPath(pid, program, [program.slice(program.lastIndexOf('/') + 1), ...args], [],
      async request => ({ onCommitFailure: () => {}, startAfterCommit: async () => {
        await session.launch(pid, request.memoryGroup!, request.targetBytes, request.targetModule, request.argv, request.envp, { maximumPages: 2048, threads: 8 },
          kernel.takeCommittedExecSecureExec(pid), true);
        return 0;
      } }));
    if (launched !== 0) throw Error('path commit ' + launched);
    return { pid, exited, done: () => done, out: () => stdout.get(pid) ?? '' };
  };
  const within = <T>(promise: Promise<T>, ms: number, what: string) => Promise.race([promise,
    sleep(ms).then(() => { throw Error(`${what} did not happen within ${ms} ms: ${JSON.stringify(debug())}`); })]);
  const pinned = () => retry(() => kernel.devicePinnedFrames());
  const images = async () => {
    // Retirement is asynchronous after the exit publishes; wait for it.
    for (const deadline = Date.now() + 10_000; ;) {
      const snapshot = await retry(() => kernel.inspectMemoryGroup(group));
      const count = typeof snapshot === 'number' ? snapshot : snapshot.images;
      if (count === 0 || Date.now() > deadline) return count;
      await sleep(10);
    }
  };
  const status = () => kernel.kgpuStatus();
  /** The kernel's automatic restart has started the second GPU worker. */
  const restartStarted = async () => {
    for (const deadline = Date.now() + 30_000; (status()?.workersStarted ?? 0) < 2;) {
      if (Date.now() > deadline) throw Error(`no automatic restart: ${JSON.stringify(debug())}`);
      await sleep(10);
    }
  };
  debug = () => ({ stdout: Object.fromEntries(stdout), stderr, fatal, diagnostics, status: status() });

  note(scenario);
  const result: Record<string, unknown> = {};
  if (scenario === 'run' || scenario === 'run-display' || scenario === 'run-display-novblank') {
    // `workerData.displaySize` (slice 6 Task 4): the display reports a
    // size, as a page's ResizeObserver does, and a stats buffer is
    // attached, as the KMS pane's is; the result carries its slots.
    let stats: Int32Array | undefined;
    if (workerData.displaySize) {
      const [width, height] = workerData.displaySize as [number, number];
      kernel.setKmsDisplaySize(1, width, height);
      stats = new Int32Array(new SharedArrayBuffer(64));
      kernel.attachKmsStats(1, stats.buffer as SharedArrayBuffer);
    }
    // `ownerTrace`: sample stats slot 8 (the DRM master's pid) while the
    // program runs. Each change is kept with its time from launch, and the
    // exit's time too, so a test can tell when the slot was set and when
    // it cleared.
    const ownerChanges: { pid: number; ms: number }[] = [];
    const started = performance.now();
    const sample = () => {
      const pid = Atomics.load(stats!, 8);
      if (ownerChanges.at(-1)?.pid !== pid) ownerChanges.push({ pid, ms: performance.now() - started });
    };
    const sampler = workerData.ownerTrace && stats ? setInterval(sample, 5) : undefined;
    const p = await launch(...(workerData.args ?? []));
    result.code = await within(p.exited, 60_000, 'exit');
    if (sampler) {
      const exitMs = performance.now() - started;
      sample();
      clearInterval(sampler);
      result.ownerChanges = ownerChanges;
      result.exitMs = exitMs;
    }
    result.stdout = p.out();
    // A program that forks prints from each process; the launched one
    // first, then its children in pid order.
    result.outputs = [...stdout.entries()].sort(([a], [b]) => a - b).map(([, text]) => text);
    result.sinkFrames = sinkFrames;
    if (stats) result.stats = Array.from(stats);
  } else if (scenario === 'run-crash') {
    // The program's first readback pins its buffer and parks in the wait;
    // the held GPU worker never answers it, and is then killed.
    const p = await launch();
    for (const deadline = Date.now() + 60_000; (await pinned()) === 0;) {
      if (fatal || p.done() || Date.now() > deadline) throw Error(`no pinned readback: ${JSON.stringify(debug())}`);
      await sleep(5);
    }
    await sleep(300);
    result.pinnedWhileHeld = await pinned();
    result.exitedWhileHeld = p.done();
    await held!.kill();
    result.code = await within(p.exited, 30_000, 'exit after kill');
    result.stdout = p.out();
  } else if (scenario === 'clear' || scenario === 'create' || scenario === 'fault') {
    const p = await launch(scenario);
    result.code = await within(p.exited, 60_000, 'exit');
    result.stdout = p.out();
  } else if (scenario === 'many') {
    const p = await launch('many', '200');
    result.code = await within(p.exited, 120_000, 'exit');
    result.stdout = p.out();
  } else if (scenario === 'exit' || scenario === 'crash-exit') {
    const p = await launch('exit');
    await waitFor(p.pid, 'submit');
    await sleep(300);
    result.pinnedWhileHeld = await pinned();
    result.exitedWhileHeld = p.done();
    if (scenario === 'exit') {
      held!.release();
      result.code = await within(p.exited, 30_000, 'exit after release');
      result.exitedAfterRelease = p.done();
    } else {
      await held!.kill();
      result.code = await within(p.exited, 30_000, 'exit after kill');
      result.exitedAfterKill = p.done();
      // The kernel's 100 ms restart has started a new worker, whose init
      // is held: the renderer stays unset until it is ready. A create
      // waits for it (slice 7 Task 3) rather than hearing ENODEV.
      await restartStarted();
      const create = await launchPath('/bin/kgpu-restart-wait', 'create');
      await sleep(500);
      result.createWaitedWhileRestarting = lines(create.pid, 'create').length === 0 && !create.done();
      heldRestart!.release();
      await kernel.restartKgpu();
      await within(create.exited, 30_000, 'create exit');
      result.createAfterReset = lines(create.pid, 'create')[0]?.[0];
      const again = await launch('clear');
      await within(again.exited, 60_000, 'clear after restart');
      result.createAfterRestart = lines(again.pid, 'create')[0]?.[0];
      result.pixelsAfterRestart = lines(again.pid, 'pixel');
    }
    result.stdout = p.out();
  } else if (scenario === 'zombie') {
    // R21/R22 with a real kernel: the program's readback submit is drained
    // and pinned; the worker fails and the device resets while the worker
    // lives on. Only then does it start, run the drained records and post
    // their readback and completions into the failed session.
    const p = await launch('exit');
    await waitFor(p.pid, 'submit');
    await sleep(300);
    result.pinnedWhileHeld = await pinned();
    held!.crash();
    result.code = await within(p.exited, 30_000, 'exit after the reset');
    const completions = status().completions;
    held!.release();
    await sleep(1_000);
    result.completionsAfterZombie = status().completions - completions;
    result.stdout = p.out();
    await held!.kill();
  } else if (scenario === 'crash-wait') {
    const p = await launch('wait');
    await waitFor(p.pid, 'submit');
    await sleep(300);
    result.waitedWhileHeld = lines(p.pid, 'wait').length > 0;
    await held!.kill();
    result.code = await within(p.exited, 30_000, 'exit after kill');
    result.stdout = p.out();
  } else if (scenario === 'lose') {
    const p = await launch('lose');
    await waitFor(p.pid, 'submit');
    await sleep(300);
    // The wait is parked: the GPU worker has not started yet.
    result.waitedWhileHeld = lines(p.pid, 'wait').length > 0;
    held!.release();
    await waitFor(p.pid, 'wait');
    // The lost renderer must take the device down through the worker's
    // failure and the kernel reset, with no help from the test; the
    // kernel's restart then starts a new worker, held here.
    await restartStarted();
    kernel.appendStdinData(p.pid, new Uint8Array([0x67]));
    // Its create waits while the restart is held (slice 7 Task 3), and
    // succeeds once the new worker serves; the hold is released well
    // inside the kernel's serve bound.
    await sleep(300);
    result.createWaitedWhileRestarting = lines(p.pid, 'create-after').length === 0 && !p.done();
    heldRestart!.release();
    await kernel.restartKgpu();
    result.code = await within(p.exited, 30_000, 'exit after loss');
    result.stdout = p.out();
    const again = await launch('clear');
    await within(again.exited, 60_000, 'clear after restart');
    result.createAfterRestart = lines(again.pid, 'create')[0]?.[0];
    result.pixelsAfterRestart = lines(again.pid, 'pixel');
  } else if (scenario === 'robust-crash') {
    // kgpu-egl-robust clears and finishes frame after frame; once it is
    // rendering, its GPU worker is killed. The program prints the reset
    // status at its next glFinish and exits, and the kernel restarts the
    // device by itself (ruling G6).
    const p = await launch('1000000');
    await waitFor(p.pid, 'strategy');
    await sleep(100);
    result.exitedBeforeKill = p.done();
    await held!.kill();
    result.code = await within(p.exited, 30_000, 'exit after kill');
    result.stdout = p.out();
    await restartStarted();
    // No embedder call starts a worker here: restartKgpu only waits for
    // the one the kernel's restart started to be ready.
    await kernel.restartKgpu();
    const again = await launchPath('/bin/kgpu-egl-clear');
    result.againCode = await within(again.exited, 60_000, 'clear after the restart');
    result.againStdout = again.out();
  } else if (scenario === 'restart-timeout' || scenario === 'restart-signal') {
    // Slice 7 ruling T1. A submission is in flight on the held first
    // worker, which is killed; the kernel's restart starts a second worker
    // whose init stays held, so the restart never serves.
    const p = await launch('exit');
    await waitFor(p.pid, 'submit');
    await held!.kill();
    await within(p.exited, 30_000, 'exit after kill');
    await restartStarted();
    const started = performance.now();
    if (scenario === 'restart-timeout') {
      // The v2 create waits until the kernel's bound declares the device
      // down, then answers ENODEV; the GPU host stops the held worker.
      const create = await launchPath('/bin/kgpu-restart-wait', 'create');
      await within(create.exited, 30_000, 'create exit');
      result.createMs = Math.round(performance.now() - started);
      result.createAnswer = lines(create.pid, 'create')[0]?.[0];
      result.statusAfterTimeout = status();
      const late = await launchPath('/bin/kgpu-restart-wait', 'create');
      await within(late.exited, 30_000, 'late create exit');
      result.lateCreateAnswer = lines(late.pid, 'create')[0]?.[0];
      // The embedder's restart brings the device back.
      await kernel.restartKgpu();
      const again = await launchPath('/bin/kgpu-restart-wait', 'create');
      await within(again.exited, 30_000, 'create after restart');
      result.createAfterRestart = lines(again.pid, 'create')[0]?.[0];
    } else {
      // A caught signal ends the waiting create with EINTR after its
      // handler; re-issued, the create waits again until the restart
      // serves.
      const create = await launchPath('/bin/kgpu-restart-wait', 'signal');
      await waitFor(create.pid, 'create');
      await sleep(300);
      result.waitingAfterSignal = !create.done() && lines(create.pid, 'create-again').length === 0;
      heldRestart!.release();
      await kernel.restartKgpu();
      result.code = await within(create.exited, 30_000, 'create exit');
      result.stdout = create.out();
    }
    result.deviceStates = deviceStates.map(state => ({ ...state, ms: Number(state.ms) - Math.round(started) }));
  } else if (scenario === 'bo-crash') {
    // Slice 5 Task 6 (rulings G6, G9): kgpu-bo makes a GPU BO and lists it
    // in submission after submission; its GPU worker is killed after the
    // first. The kernel restarts the device, which must first give the new
    // executor the live BO, or the program's next listing faults it.
    const p = await launch();
    await waitFor(p.pid, 'round');
    result.firstRound = lines(p.pid, 'round')[0];
    await held!.kill();
    // The restarted worker is ready (the kernel's restart started it); the
    // program's rounds from here on run on the new executor.
    await kernel.restartKgpu();
    kernel.appendStdinData(p.pid, new Uint8Array([0x72]));
    result.code = await within(p.exited, 60_000, 'exit after the restart');
    result.stdout = p.out();
  } else if (scenario === 'display-down') {
    // Slice 5 Task 8a, review focus 3: kgpu-kms-dumb flips continuously;
    // its GPU worker is killed four times, so the kernel's restart policy
    // keeps the device down after the fourth (three resets in 60 s
    // restart, ruling G6). Every pending flip must still complete, from
    // the kernel worker's timer vblanks.
    const p = await launch(String(workerData.flips ?? 240));
    for (const deadline = Date.now() + 60_000; lines(p.pid, 'flip').length < 3;) {
      if (fatal || p.done() || Date.now() > deadline) throw Error(`no flips: ${JSON.stringify(debug())}`);
      await sleep(5);
    }
    for (let reset = 1; reset <= 4; reset++) {
      await workers.at(-1)!.terminate();
      for (const deadline = Date.now() + 30_000; (status()?.resets ?? 0) < reset
        || (reset < 4 && (status()?.workersStarted ?? 0) < reset + 1);) {
        if (fatal || Date.now() > deadline) throw Error(`reset ${reset} did not happen: ${JSON.stringify(debug())}`);
        await sleep(5);
      }
      if (reset < 4) await sleep(150);
    }
    result.flipsWhenDown = lines(p.pid, 'flip').length;
    result.code = await within(p.exited, 60_000, 'exit with the device down');
    result.stdout = p.out();
  } else throw Error('unknown scenario ' + scenario);
  result.imagesAfter = await images();
  result.pinnedAfter = await pinned();
  result.status = status();
  result.stderr = stderr; result.fatal = fatal; result.diagnostics = diagnostics;
  await session.destroy();
  await kernel.shutdownKgpu();
  return result;
}

let stage = 'start';
let debug: () => unknown = () => undefined;
const note = (next: string) => { stage = next; };
// A hang must report where it stopped instead of ending the Worker silently.
const watchdog = setTimeout(() => {
  let state: unknown;
  try { state = debug(); } catch (error) { state = String(error); }
  parentPort!.postMessage({ failure: `fixture stalled at ${stage}: ${JSON.stringify(state)}` });
}, 140_000);
try { parentPort!.postMessage(await execute()); }
catch (e) { parentPort!.postMessage({ failure: `${String(e)} (at ${stage})`, stack: e instanceof Error ? e.stack : undefined }); }
finally { clearTimeout(watchdog); parentPort!.close(); }
