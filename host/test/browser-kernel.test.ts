/**
 * BrowserComputer — main-thread proxy tests.
 *
 * BrowserComputer runs in the browser main thread and spawns a dedicated Web
 * Worker that hosts KernelDriver. We can't actually run that
 * worker in vitest (Vite-specific URL imports + Web Worker API), so these
 * tests stub `globalThis.Worker` with a fake that captures messages and
 * lets the test simulate replies. This validates BrowserComputer's
 * message-protocol contract without booting a real kernel.
 *
 * Higher-level integration coverage of the same `fetchInKernel` path runs
 * through Node in `in-kernel-http.test.ts`, which exercises the actual
 * kernel-worker pump end-to-end.
 */
import { zstdCompressSync } from "node:zlib";
import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { WASM_PAGE_SIZE } from "../src/shared/constants";
import { ERRNO } from "../src/generated/abi";
import { COMPUTER_REQUEST } from "../src/shared/request-record";
import { encodeOwnerProgram } from "../src/shared/owner-program";
import { describeChanges, describeFile, readComputerRequest } from "./support/computer-requests";
import type { HttpResponse } from "../src/networking/in-kernel-http";
import { PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "../src/shared/kernel-realm-destroy";

const defaultArtifactModuleState = vi.hoisted(() => ({ loads: 0 }));
vi.mock("../src/vfs/opfs-file-reference", () => ({ referenceOpfsFile: async () => ({ path: ["probe.vfs"] }) }));
// Resolves once the script of the Worker that makes resume code is there.
const forkResumeScript = vi.hoisted(() => ({ fetched: Promise.resolve() }));
vi.mock("../src/kernel/browser/fork-resume-service", () => ({
  fetchBrowserForkResumeServiceScript: () => forkResumeScript.fetched,
}));
vi.mock("../src/owner/browser/kernel-default-artifacts", () => {
  defaultArtifactModuleState.loads += 1;
  return {
    browserKernelDefaultArtifactUrls: {
      kernelWasm: "stub://default-kernel",
    },
    // WHY a function, not a URL constant: the canonical rootfs is resolved on
    // demand so it stays out of every entry point's eager dependency graph.
    browserDefaultRootfsVfsUrl: async () => "stub://default-rootfs",
  };
});

// ---------------------------------------------------------------------------
// Mock Worker
// ---------------------------------------------------------------------------

interface CapturedMessage {
  data: any;
  transfer: Transferable[];
}

class MockWorker {
  /** Kernel Workers. The Worker supervisor beside each is in `supervisors`. */
  static instances: MockWorker[] = [];
  static supervisors: MockWorker[] = [];
  static detachTransfers = false;
  url: string | URL;
  options: any;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onerror: ((e: { message: string }) => void) | null = null;
  sent: CapturedMessage[] = [];
  terminated = false;

  constructor(url: string | URL, options?: any) {
    this.url = url;
    this.options = options;
    MockWorker.instances.push(this);
  }
  postMessage(data: unknown, transfer: Transferable[] = []) {
    // BrowserComputer starts the Worker supervisor as the kernel Worker's
    // sibling (host/src/supervisor/supervisor.ts); its first message names it.
    if ((data as { type?: unknown } | null)?.type === "kandelo_worker_supervisor") {
      const index = MockWorker.instances.indexOf(this);
      if (index >= 0) MockWorker.instances.splice(index, 1);
      MockWorker.supervisors.push(this);
    }
    if (MockWorker.detachTransfers) {
      const cloned = structuredClone(data, { transfer });
      this.sent.push({ data: cloned, transfer: [...transfer] });
      return;
    }
    this.sent.push({ data, transfer });
  }
  addEventListener(_type: string, _h: (e: any) => void) {
    // BrowserComputer registers a `message` listener for the ready handshake
    // via addEventListener; route to onmessage so simulateMessage hits both.
    if (_type === "message") this._extra.push(_h);
  }
  removeEventListener(_type: string, h: (e: any) => void) {
    const idx = this._extra.indexOf(h);
    if (idx >= 0) this._extra.splice(idx, 1);
  }
  terminate() {
    this.terminated = true;
  }
  /** Test helper. */
  simulateMessage(data: unknown) {
    const ev = { data };
    this.onmessage?.(ev as any);
    for (const h of [...this._extra]) h(ev);
  }
  /** Last message of a given `type`. */
  lastMessage(type: string): any | undefined {
    for (let i = this.sent.length - 1; i >= 0; i--) {
      if ((this.sent[i]!.data as any)?.type === type) return this.sent[i]!.data;
    }
    return undefined;
  }

  private _extra: Array<(e: any) => void> = [];
}

function stubPersistenceWebLocks(): Set<string> {
  const held = new Set<string>();
  vi.stubGlobal("navigator", {
    locks: {
      request: async (name: string, _options: unknown, operation: (lock: object | null) => Promise<unknown>) => {
        if (held.has(name)) return operation(null);
        held.add(name);
        try {
          return await operation({ name });
        } finally {
          held.delete(name);
        }
      },
    },
  });
  return held;
}

// SharedArrayBuffer + WebAssembly.Memory aren't available in some Node
// configurations. We use the real ones (Node supports them).
/** Of the copy of the module that the test has loaded. */
let internals: typeof import("../src/owner/browser/computer").internals;

async function loadBrowserComputer() {
  // Dynamic import after globals are stubbed.
  const mod = await import("../src/owner/browser/computer");
  internals = mod.internals;
  return mod.BrowserComputer as typeof import("../src/owner/browser/computer").BrowserComputer;
}

function browserAudioGlobals() {
  const addModule = vi.fn(async () => {});
  const context = {
    state: "suspended" as AudioContextState,
    sampleRate: 48_000,
    baseLatency: 0.01,
    outputLatency: 0.02,
    renderQuantumSize: 128,
    destination: {},
    gain: { gain: { value: 1 }, connect: vi.fn(), disconnect: vi.fn() },
    createGain: vi.fn(function (this: typeof context) {
      return this.gain;
    }),
    audioWorklet: { addModule },
    onstatechange: null as (() => void) | null,
    resume: vi.fn(async function (this: typeof context) {
      this.state = "running";
      this.onstatechange?.();
    }),
    suspend: vi.fn(async function (this: typeof context) {
      this.state = "suspended";
      this.onstatechange?.();
    }),
    close: vi.fn(async function (this: typeof context) {
      this.state = "closed";
      this.onstatechange?.();
    }),
  };
  const port = {
    onmessage: null as ((event: MessageEvent) => void) | null,
    postMessage: vi.fn((message: { type: string }) => {
      if (message.type === "detach") queueMicrotask(() => port.onmessage?.({ data: { type: "detached" } } as MessageEvent));
    }),
    close: vi.fn(),
  };
  const node = {
    port,
    onprocessorerror: null as (() => void) | null,
    connect: vi.fn(),
    disconnect: vi.fn(),
  };
  let nodeOptions: AudioWorkletNodeOptions | undefined;
  const AudioContextCtor = vi.fn(function () {
    return context;
  });
  const AudioWorkletNodeCtor = vi.fn(function (
    _context: AudioContext,
    _name: string,
    options: AudioWorkletNodeOptions,
  ) {
    nodeOptions = options;
    return node;
  });
  vi.stubGlobal("AudioContext", AudioContextCtor);
  vi.stubGlobal("AudioWorkletNode", AudioWorkletNodeCtor);
  return {
    addModule,
    context,
    node,
    AudioContextCtor,
    AudioWorkletNodeCtor,
    get nodeOptions() { return nodeOptions; },
  };
}


/** Start a computer and run `path`. */
const startWith = (kernel: import("../src/owner/browser/computer").BrowserComputer, path: string) =>
  kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) }).then(() => kernel.spawn(path, [path]));

describe("BrowserComputer", () => {
  beforeEach(() => {
    // [RUNTIME-WORKAROUND: WEBKIT-AUDIOWORKLET-CLOSE-LEAK]
    // browser-pcm-driver.ts holds one page-wide AudioContext in module scope
    // and deliberately never closes it, so without this reset a later test's
    // driver reuses an earlier test's mock context and its own suspend/close
    // spies are never called.
    vi.resetModules();
    MockWorker.instances = [];
    MockWorker.supervisors = [];
    MockWorker.detachTransfers = false;
    vi.stubGlobal("Worker", MockWorker as any);
    // Provide a fetch stub for the default kernel of start()
    // fetch path. Tests that exercise init/boot pass kernelWasm explicitly,
    // but the constructor logs reference globalThis.fetch when it shouldn't —
    // this is a defensive stub to keep failures readable.
    vi.stubGlobal("fetch", vi.fn(async () => {
      throw new Error("BrowserComputer test should not fetch");
    }));
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("forwards exact generation observations without manufacturing a Worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const callback = vi.fn((_event: import("../src/shared/process-generation-observation").ProcessGenerationEvent) => { throw Error("observer"); });
    const kernel = new BrowserComputer({}, { onProcessGenerationEvent: callback });
    const event = { kind: "admitted" as const, pid: 41, executionId: 9 };
    const testable = internals(kernel) as unknown as { handleWorkerMessage(message: unknown, observationRealm?: number): void };
    expect(() => testable.handleWorkerMessage({ type: "process_generation_event", event }, 7)).not.toThrow();
    expect(callback).toHaveBeenCalledWith({ ...event, realmId: 7 });
    expect(Object.isFrozen(callback.mock.calls[0][0])).toBe(true);
    expect(callback.mock.calls[0][0]).not.toBe(event);
    expect(MockWorker.instances).toHaveLength(0);
  });

  it.each([false, true])("selects process generation observation at normal init (%s)", async enabled => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer({}, {
      onProcessGenerationEvent: enabled ? () => {} : undefined,
    });
    const init = kernel.start({ from: new Uint8Array([4, 5, 6]), kernel: new Uint8Array([1, 2, 3]).buffer });
    await vi.waitFor(() => expect(MockWorker.instances[0]?.lastMessage("init")).toBeDefined());
    const worker = MockWorker.instances[0]!;
    expect(worker.lastMessage("init").observeProcessGenerations).toBe(enabled);
    worker.simulateMessage({ type: "ready" });
    await init;
  });

  it("constructs without spawning a worker (kernel-owned VFS)", async () => {
    const BrowserComputer = await loadBrowserComputer();
    // The constructor allocates only the small shm SAB — no VFS SAB and no
    // worker until start().
    new BrowserComputer();
    expect(MockWorker.instances).toHaveLength(0);
  });

  it("does not load or fetch default artifacts when both byte arrays are explicit", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const kernelWasm = new Uint8Array([1, 2, 3]).buffer;
    const vfsImage = new Uint8Array([4, 5, 6]);
    const initPromise = kernel.start({ from: vfsImage, kernel: kernelWasm });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const init = worker.lastMessage("init");
    expect(defaultArtifactModuleState.loads).toBe(0);
    expect(globalThis.fetch).not.toHaveBeenCalled();
    expect(new Uint8Array(init.kernelWasmBytes)).toEqual(
      new Uint8Array(kernelWasm),
    );
    expect(init.platform.image.bytes).toBe(vfsImage);

    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("has started only when the script for the first fork is there", async () => {
    const script = Promise.withResolvers<void>();
    forkResumeScript.fetched = script.promise;
    try {
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer();
      let started = false;
      const start = kernel.start({ from: Uint8Array.of(1), kernel: new ArrayBuffer(1) }).then(() => { started = true; });
      await new Promise(resolve => setTimeout(resolve, 0));
      MockWorker.instances[0]!.simulateMessage({ type: "ready" });
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(started).toBe(false);
      script.resolve();
      await start;
    } finally {
      forkResumeScript.fetched = Promise.resolve();
    }
  });

  it("routes scalar snapshot progress only to its live export request", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const init = kernel.start({ from: Uint8Array.of(1), kernel: new ArrayBuffer(1) });
    await new Promise(resolve => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await init;
    const progress = vi.fn();
    const exporting = internals(kernel).exportRootfsImageToFile({} as FileSystemFileHandle, progress);
    await vi.waitFor(() => expect(worker.lastMessage("export_rootfs_image_to_file")).toBeDefined());
    const request = worker.lastMessage("export_rootfs_image_to_file");
    expect(request.file).toEqual({ path: ["probe.vfs"] });
    expect(request.reportProgress).toBe(true);
    const event = { phase: "hashing", completed: 4, total: 8 };
    worker.simulateMessage({ type: "rootfs_image_export_progress", requestId: request.requestId + 1, progress: event });
    expect(progress).not.toHaveBeenCalled();
    worker.simulateMessage({ type: "rootfs_image_export_progress", requestId: request.requestId, progress: event });
    expect(progress).toHaveBeenCalledExactlyOnceWith(event);
    worker.simulateMessage({ type: "response", requestId: request.requestId, result: { length: 8, imageSha256: "a".repeat(64) } });
    await exporting;
    worker.simulateMessage({ type: "rootfs_image_export_progress", requestId: request.requestId, progress: event });
    expect(progress).toHaveBeenCalledTimes(1);
    const rejected = internals(kernel).exportRootfsImageToFile({} as FileSystemFileHandle, progress);
    await vi.waitFor(() => expect(worker.lastMessage("export_rootfs_image_to_file").requestId).not.toBe(request.requestId));
    const failedRequest = worker.lastMessage("export_rootfs_image_to_file");
    worker.simulateMessage({ type: "response", requestId: failedRequest.requestId, error: "storage full" });
    await expect(rejected).rejects.toThrow("storage full");
    worker.simulateMessage({ type: "rootfs_image_export_progress", requestId: failedRequest.requestId, progress: event });
    expect(progress).toHaveBeenCalledTimes(1);
  });

  it("fetches the bundled kernel only when kernel bytes are omitted", async () => {
    const defaultKernel = new Uint8Array([7, 8, 9]);
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      expect(url).toBe("stub://default-kernel");
      return {
        arrayBuffer: async () => defaultKernel.buffer.slice(0),
      };
    }));
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const vfsImage = new Uint8Array([10, 11]);
    const initPromise = kernel.start({ from: vfsImage });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const init = worker.lastMessage("init");
    expect(globalThis.fetch).toHaveBeenCalledTimes(1);
    expect(new Uint8Array(init.kernelWasmBytes)).toEqual(defaultKernel);
    expect(init.platform.image.bytes).toBe(vfsImage);

    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("fetches the bundled rootfs only for the default VFS sentinel", async () => {
    const defaultRootfs = new Uint8Array([12, 13, 14]);
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      expect(url).toBe("stub://default-rootfs");
      return {
        ok: true,
        arrayBuffer: async () => defaultRootfs.buffer.slice(0),
      };
    }));
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const kernelWasm = new Uint8Array([15, 16]).buffer;
    const initPromise = kernel.start({ from: "default", kernel: kernelWasm });

    // The rootfs URL is resolved on demand, so boot waits on a dynamic module
    // load and one extra await before the worker is constructed.
    while (MockWorker.instances.length === 0) {
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
    const worker = MockWorker.instances[0]!;
    const init = worker.lastMessage("init");
    expect(globalThis.fetch).toHaveBeenCalledTimes(1);
    expect(new Uint8Array(init.kernelWasmBytes)).toEqual(
      new Uint8Array(kernelWasm),
    );
    expect(init.platform.image.bytes).toEqual(defaultRootfs);

    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("snapshots and transfers an exhaustive lazy-asset binding to the worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const source = new Uint8Array([1, 2, 3, 4]);
    const url = "https://github.com/example/project/releases/download/v1/a.tar.gz";
    const initPromise = internals(kernel).start({
      from: new Uint8Array(0),
      kernel: new ArrayBuffer(8),
      lazyFiles: { closedAssets: [{
        url,
        bytes: source,
      }] },
    });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const captured = worker.sent.find(({ data }) => data?.type === "init")!;
    const sentAsset = captured.data.lazyFiles.closedAssets[0];
    expect(sentAsset.bytes).not.toBe(source);
    expect(captured.transfer).toContain(sentAsset.bytes.buffer);
    expect(captured.transfer).not.toContain(source.buffer);
    source.fill(9);
    expect(sentAsset.bytes).toEqual(new Uint8Array([1, 2, 3, 4]));

    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("preserves caller bytes by copying an image", async () => {
    MockWorker.detachTransfers = true;
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const sourceBuffer = new ArrayBuffer(4);
    new Uint8Array(sourceBuffer).set([1, 2, 3, 4]);
    const source = new Uint8Array(sourceBuffer);
    const initPromise = kernel.start({ from: source, kernel: new ArrayBuffer(8) });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const captured = worker.sent.find(({ data }) => data?.type === "init")!;
    expect(captured.transfer).not.toContain(sourceBuffer);
    expect(sourceBuffer.byteLength).toBe(4);
    expect(source).toEqual(new Uint8Array([1, 2, 3, 4]));
    source.fill(9);
    expect(captured.data.platform.image.bytes).toEqual(new Uint8Array([1, 2, 3, 4]));

    worker.simulateMessage({ type: "ready" });
    await initPromise;
    expect(sourceBuffer.byteLength).toBe(4);
  });

  it("leaves a compressed image to the kernel's Worker, so that the page does not stand still", async () => {
    MockWorker.detachTransfers = true;
    const BrowserComputer = await loadBrowserComputer();
    const image = new Uint8Array(zstdCompressSync(new Uint8Array(1 << 20)));
    const compressed = image.slice();
    // The page keeps the image, and can start another computer from it.
    for (const at of [0, 1]) {
      const started = new BrowserComputer().start({ from: image, kernel: new ArrayBuffer(8) });
      await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(at + 1));
      const worker = MockWorker.instances[at]!;
      await vi.waitFor(() => expect(worker.lastMessage("init")).toBeDefined());
      expect(worker.lastMessage("init").platform.image.bytes).toEqual(compressed);
      worker.simulateMessage({ type: "ready" });
      await started;
      expect(image).toEqual(compressed);
    }

    // The kernel's Worker finds that an image is broken. No Worker stays.
    const refused = expect(new BrowserComputer().start({ from: image.slice(0, 20), kernel: new ArrayBuffer(8) }))
      .rejects.toThrow("broken image");
    await vi.waitFor(() => expect(MockWorker.instances[2]?.lastMessage("init")).toBeDefined());
    MockWorker.instances[2]!.simulateMessage({ type: "init_error", error: "broken image" });
    await refused;
    expect([MockWorker.instances[2]!.terminated, MockWorker.supervisors[2]!.terminated]).toEqual([true, true]);
  });

  it("detaches exactly the caller-owned buffer of a transferred image", async () => {
    MockWorker.detachTransfers = true;
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const owned = new ArrayBuffer(4);
    new Uint8Array(owned).set([4, 3, 2, 1]);
    const initPromise = internals(kernel).start({
      from: owned,
      kernel: new ArrayBuffer(8),
      transferImage: true,
      lazyFiles: { assetDirectory: "https://example.test/deployment/vfs-group/" },
    });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const captured = worker.sent.find(({ data }) => data?.type === "init")!;
    expect(owned.byteLength).toBe(0);
    expect(captured.data.platform.image.bytes).toEqual(new Uint8Array([4, 3, 2, 1]));
    expect(captured.data.lazyFiles.assetDirectory).toBe("https://example.test/deployment/vfs-group/");

    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("keeps an explicitly empty lazy transport closed in the worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = internals(kernel).start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8), lazyFiles: { closedAssets: [] } });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    expect(worker.lastMessage("init").lazyFiles.closedAssets).toEqual([]);
    worker.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("snapshots the complete CORS proxy configuration before worker startup", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const allowedRequestHeaderNames = [
      "Accept",
      "content-type",
      "Accept",
    ];
    const corsProxy = {
      url: "https://proxy.example/?url=",
      allowedRequestHeaderNames,
      allowAnonymousGetHeaderOmission: true,
    };
    const kernel = new BrowserComputer({
      corsProxy,
    });
    corsProxy.url = "https://mutated.example/?url=";
    allowedRequestHeaderNames.splice(
      0,
      allowedRequestHeaderNames.length,
      "x-mutated",
    );

    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });

    await new Promise((r) => setTimeout(r, 0));
    expect(MockWorker.instances).toHaveLength(1);
    const w = MockWorker.instances[0]!;
    const init = w.lastMessage("init");
    expect(init.platform.corsProxy).toEqual({
      url: "https://proxy.example/?url=",
      allowedRequestHeaderNames: ["Accept", "content-type", "Accept"],
      allowAnonymousGetHeaderOmission: true,
    });

    w.simulateMessage({ type: "ready" });
    await initPromise;
  });

  it("starts a worker, sends init, and runs a program once it is ready", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();

    const bootPromise = startWith(kernel, "/init");

    // Worker should be created and the init message posted.
    await new Promise((r) => setTimeout(r, 0));
    expect(MockWorker.instances).toHaveLength(1);
    const w = MockWorker.instances[0]!;
    const init = w.lastMessage("init");
    expect(init).toBeDefined();
    expect(init.argv).toBeUndefined();
    expect(init.kernelWasmBytes).toBeInstanceOf(ArrayBuffer);

    // Simulate the worker becoming ready, then reply to the spawn request.
    w.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));

    const spawn = w.lastMessage("run_program");
    expect(spawn).toBeDefined();
    expect(spawn.program).toBe("/init");
    expect(typeof spawn.requestId).toBe("number");

    w.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 100,
    });
    const { pid, exit } = await bootPromise;
    expect(pid).toBe(100);

    let exitResolved: number | null = null;
    exit.then((code) => { exitResolved = code; });
    expect(exitResolved).toBeNull();
    w.simulateMessage({ type: "exit", pid: 100, status: 7 });
    expect(await exit).toBe(7);
  });

  it("preserves a short exit that precedes the spawn response continuation", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const spawnPromise = kernel.spawn("/bin/true", ["/bin/true"]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const spawn = worker.lastMessage("run_program");
    worker.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 101,
    });
    // A tiny process can exit before the resolved request promise resumes and
    // installs its pid-indexed waiter on the browser main thread.
    worker.simulateMessage({ type: "exit", pid: 101, status: 0 });

    const { pid, exit } = await spawnPromise;
    expect(pid).toBe(101);
    expect(await Promise.race([
      exit,
      new Promise<number>((resolve) => setTimeout(() => resolve(-999), 50)),
    ])).toBe(0);
  });

  it("tells the kernel all about a program in one message", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const events: unknown[] = [];
    const kernel = new BrowserComputer({}, { env: ["HOME=/root"], onProcessEvent: (event: unknown) => events.push(event) });
    const init = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await init;
    const order = async (start: () => Promise<unknown>) => {
      const started = start();
      const message = worker.lastMessage("run_program");
      worker.simulateMessage({ type: "response", requestId: message.requestId, result: 7 });
      worker.simulateMessage({ type: "exit", pid: 7, status: 0 });
      await started;
      return message;
    };
    const certificates = "/etc/ssl/certs/ca-certificates.crt";
    const env = (own: string[]) => [...own, `SSL_CERT_FILE=${certificates}`, "SSL_CERT_DIR=/etc/ssl/certs",
      `GIT_SSL_CAINFO=${certificates}`, `CURL_CA_BUNDLE=${certificates}`];
    const end = new Uint8Array();

    const how = { cwd: "/tmp", uid: 1, gid: 2 };
    const file = await order(() => kernel.spawn("/bin/sh", ["sh", "-c", ":"], { ...how, env: ["A=1"] }));
    expect(file).toMatchObject({ program: "/bin/sh", hear: false, stdin: end });
    expect(file.order).toEqual(encodeOwnerProgram({ ...how, argv: ["sh", "-c", ":"], env: env(["A=1"]) }));

    const bytes = new ArrayBuffer(8);
    const terminal = await order(() => kernel.spawn(bytes, ["sh"], { pty: true, ptyRows: 30, ptyCols: 90 }).then(({ exit }) => exit));
    expect(terminal).toMatchObject({ program: new ArrayBuffer(8), hear: false, stdin: undefined });
    expect(terminal.order).toEqual(encodeOwnerProgram({
      argv: ["sh"], env: env(["HOME=/root"]), terminal: { rows: 30, columns: 90 },
    }));
    expect(bytes.byteLength, "the caller keeps its bytes").toBe(8);

    const open = async (options: object) => (await order(() => kernel.spawn(bytes, ["cat"], options).then(({ exit }) => exit))).stdin;
    expect(await open({ stdin: new Uint8Array([1]) })).toEqual(new Uint8Array([1]));
    expect(await open({ stdin: "open" })).toBeUndefined();
    expect(await open({})).toEqual(end);

    expect(events).toHaveLength(10);
    expect(events).toContainEqual({ kind: "spawn", pid: 7 });
  });

  it("uses the worker pid when fork has reserved the preceding pid", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const bootPromise = startWith(kernel, "/bin/parent");
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const initialSpawn = worker.lastMessage("run_program");
    worker.simulateMessage({
      type: "response",
      requestId: initialSpawn.requestId,
      result: 100,
    });
    await bootPromise;
    worker.simulateMessage({ type: "proc_event", kind: "spawn", pid: 101, ppid: 100 });

    const started = kernel.spawn(new ArrayBuffer(8), ["/bin/true"]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const spawn = worker.lastMessage("run_program");

    // The main thread cannot know that a guest fork has reserved pid 101 but
    // has not yet finished registering its process worker. Only the Rust
    // kernel's authoritative task-ID allocator can assign the next ID safely.
    expect(spawn).not.toHaveProperty("pid");
    worker.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 102,
    });
    worker.simulateMessage({ type: "exit", pid: 102, status: 0 });

    expect(await Promise.race([
      started.then(({ exit }) => exit),
      new Promise<number>((resolve) => setTimeout(() => resolve(-999), 50)),
    ])).toBe(0);
    expect((await started).pid).toBe(102);
  });

  it("delivers host diagnostics without contaminating guest stderr", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const onHostDiagnostic = vi.fn();
    const onStderr = vi.fn();
    const kernel = new BrowserComputer({
      onHostDiagnostic,
      onStderr,
    });

    const bootPromise = startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));
    const spawn = worker.lastMessage("run_program");
    worker.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 100,
    });
    await bootPromise;

    worker.simulateMessage({
      type: "host_diagnostic",
      pid: 100,
      status: 132,
      source: "process worker failure",
      message: "[process-worker] RuntimeError: unreachable",
    });

    expect(onHostDiagnostic).toHaveBeenCalledOnce();
    expect(onHostDiagnostic).toHaveBeenCalledWith({
      pid: 100,
      status: 132,
      source: "process worker failure",
      message: "[process-worker] RuntimeError: unreachable",
    });
    expect(onStderr).not.toHaveBeenCalled();
  });

  it("attributes browser stdout and stderr to the emitting process", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const onStdout = vi.fn();
    const onStderr = vi.fn();
    const kernel = new BrowserComputer({ onStdout, onStderr });
    const handle = (
      internals(kernel) as unknown as { handleWorkerMessage(message: unknown): void }
    ).handleWorkerMessage.bind(internals(kernel));
    const stdout = new Uint8Array([1, 2]);
    const stderr = new Uint8Array([3, 4]);

    handle({ type: "stdout", pid: 41, data: stdout });
    handle({ type: "stderr", pid: 314, data: stderr });

    expect(onStdout).toHaveBeenCalledWith(41, stdout);
    expect(onStderr).toHaveBeenCalledWith(314, stderr);
  });

  it("reports a worker-level error as a host diagnostic, not guest stderr", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const onHostDiagnostic = vi.fn();
    const onStderr = vi.fn();
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    const kernel = new BrowserComputer({
      onHostDiagnostic,
      onStderr,
    });

    const bootPromise = startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));
    const spawn = worker.lastMessage("run_program");
    worker.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 100,
    });
    const { exit } = await bootPromise;
    const exitRejection = expect(exit).rejects.toThrow(
      "Kernel worker error: worker crashed",
    );

    const owner = internals(kernel).getOwnedJobLifetime();
    expect(owner.closed).toBe(false);
    worker.onerror?.({ message: "worker crashed" });
    await exitRejection;
    expect(owner.closed).toBe(true);

    expect(onHostDiagnostic).toHaveBeenCalledOnce();
    expect(onHostDiagnostic).toHaveBeenCalledWith({
      pid: 0,
      source: "kernel worker",
      message: "[BrowserComputer] kernel worker error: worker crashed",
    });
    expect(onStderr).not.toHaveBeenCalled();
    expect(consoleError).toHaveBeenCalledWith(
      "[BrowserComputer] kernel worker error: worker crashed",
    );
  });

  it("fails pending and future work when the kernel worker reports a fatal instance", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const spawnPromise = kernel.spawn("/bin/sleep", ["/bin/sleep"]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const spawn = worker.lastMessage("run_program");
    worker.simulateMessage({
      type: "response",
      requestId: spawn.requestId,
      result: 101,
    });
    const { exit } = await spawnPromise;

    const pendingRequest = internals(kernel).getKernelMemoryPages();
    const fatalMessage = "reserved transfer execution trapped";
    const pendingRejection = expect(pendingRequest).rejects.toThrow(
      `Kernel worker failed: ${fatalMessage}`,
    );
    const exitRejection = expect(exit).rejects.toThrow(
      `Kernel worker failed: ${fatalMessage}`,
    );
    const messagesBeforeFatal = worker.sent.length;

    const owner = internals(kernel).getOwnedJobLifetime();
    expect(owner.closed).toBe(false);
    worker.simulateMessage({ type: "kernel_fatal", error: fatalMessage });

    await Promise.all([pendingRejection, exitRejection]);
    expect(worker.terminated).toBe(true);
    expect(owner.closed).toBe(true);

    await expect(internals(kernel).getKernelMemoryPages()).rejects.toThrow(
      `Kernel worker failed: ${fatalMessage}`,
    );
    expect(worker.sent).toHaveLength(messagesBeforeFatal);
  });

  it("rejects initialization when the kernel becomes fatal before ready", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;

    worker.simulateMessage({
      type: "kernel_fatal",
      error: "kernel initialization trapped",
    });

    await expect(initPromise).rejects.toThrow(
      "Kernel worker failed: kernel initialization trapped",
    );
    expect(worker.terminated).toBe(true);
  });

  it("forwards posix_spawn parentage from the browser kernel worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const processEvents: Array<{
      kind: "spawn" | "exec" | "exit";
      pid: number;
      ppid?: number;
      exitStatus?: number;
    }> = [];
    const kernel = new BrowserComputer({}, {
      onProcessEvent: (event) => processEvents.push(event),
    });

    const bootPromise = startWith(kernel, "/init");
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const spawn = worker.lastMessage("run_program");
    worker.simulateMessage({ type: "response", requestId: spawn.requestId, result: 100 });
    await bootPromise;

    processEvents.length = 0;
    worker.simulateMessage({ type: "proc_event", kind: "spawn", pid: 101, ppid: 100 });
    worker.simulateMessage({ type: "proc_event", kind: "exec", pid: 101 });

    expect(processEvents).toEqual([
      { kind: "spawn", pid: 101, ppid: 100 },
      { kind: "exec", pid: 101 },
    ]);
  });

  it("readFileFromVfs round-trips a path to the worker and back", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    void startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const w = MockWorker.instances[0]!;
    w.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));

    const readPromise = kernel.readFileFromVfs("/sqlite/testrunner.db");
    await new Promise((r) => setTimeout(r, 0));
    const { requestId, record } = w.lastMessage("computer_request");
    expect(readComputerRequest({ record })).toMatchObject({
      kind: COMPUTER_REQUEST.readFile, name: "/sqlite/testrunner.db", values: [0, 64 * 1024 * 1024, 1, 0] });
    // The answer comes in pieces, and not all of them at once.
    const answer = (pieces: Uint8Array[], end?: number) =>
      w.simulateMessage({ type: "computer_answer", requestId, pieces, end });
    answer([describeFile(0o100644, 3)]);
    answer([new Uint8Array([1]), new Uint8Array([2])]);
    answer([new Uint8Array([3])], 0);
    expect(await readPromise).toEqual(new Uint8Array([1, 2, 3]));
    for (const [end, outcome] of [[2, null], [20, null], [21, null],
      [5, "rootfs read failed: /x (errno 5)"], [27, "use ranged reads"]] as const) {
      const failed = kernel.readFileFromVfs("/x").catch((error: Error) => error.message);
      await new Promise((r) => setTimeout(r, 0));
      w.simulateMessage({ type: "computer_answer", requestId: w.lastMessage("computer_request").requestId, pieces: [], end });
      if (outcome === null) expect(await failed).toBeNull();
      else expect(await failed).toContain(outcome);
    }
  });

  it("readDirFromVfs round-trips a path to the worker and back", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    void startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const w = MockWorker.instances[0]!;
    w.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));

    const listPromise = kernel.readDirFromVfs("/home/maker/mcp");
    await new Promise((r) => setTimeout(r, 0));
    const { requestId, record } = w.lastMessage("computer_request");
    expect(readComputerRequest({ record })).toMatchObject({ kind: COMPUTER_REQUEST.listDirectory, name: "/home/maker/mcp" });
    const word = (value: number) => new Uint8Array(new Uint32Array([value]).buffer);
    const blob = (text: string) => [word(text.length), new TextEncoder().encode(text)];
    w.simulateMessage({ type: "computer_answer", requestId, end: 0, pieces: [
      ...blob("run_command.json"), describeFile(0o100644, 12), ...blob(""), word(0),
      ...blob("link"), describeFile(0o120777, 5), ...blob("there"), word(1),
    ] });
    expect(await listPromise).toEqual([
      { name: "run_command.json", mode: 0o100644, size: 12, uid: 0, gid: 0, changed: false },
      { name: "link", mode: 0o120777, size: 5, uid: 0, gid: 0, target: "there", changed: true },
    ]);
  });

  it("subscribeVfsChanges watches a prefix in the worker and fans out matching events", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    void startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const w = MockWorker.instances[0]!;
    w.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));

    const seen: unknown[] = [];
    const off = internals(kernel).subscribeVfsChanges("/home/maker/mcp", (event) => seen.push(event));
    const offOther = internals(kernel).subscribeVfsChanges("/home/maker/mcp", () => {});
    const watches = w.sent.filter(({ data }) => (data as any).type === "computer_request");
    expect(watches).toHaveLength(1);
    const { requestId, record } = watches[0]!.data as any;
    expect(readComputerRequest({ record })).toMatchObject({ kind: COMPUTER_REQUEST.watch, name: "/home/maker/mcp" });

    const changes = [
      { kind: "modify" as const, path: "/home/maker/mcp/foo.json" },
      { kind: "delete" as const, path: "/home/maker/mcp/old.json" },
    ];
    const answer = { type: "computer_answer", requestId, pieces: [describeChanges(changes)] };
    w.simulateMessage(answer);
    expect(seen).toEqual(changes.map((change) => ({ ...change, t: expect.any(Number) })));

    off();
    expect(w.sent.some(({ data }) => (data as any).type === "computer_request_end")).toBe(false);
    offOther();
    expect(w.lastMessage("computer_request_end")).toEqual({ type: "computer_request_end", requestId });
    w.simulateMessage(answer);
    expect(seen).toHaveLength(2);
  });

  it("signalProcess round-trips through the browser kernel worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const signalPromise = kernel.signalProcess(41, 15);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const signal = worker.lastMessage("computer_request");
    expect(readComputerRequest(signal)).toMatchObject({ kind: COMPUTER_REQUEST.signal, name: "", values: [41, 15, 0, 0] });
    worker.simulateMessage({ type: "computer_answer", requestId: signal.requestId, pieces: [], end: 0 });
    await expect(signalPromise).resolves.toBe(true);

    for (const [end, answer] of [[ERRNO.ESRCH, false], [ERRNO.EINVAL, "signal failed (errno 22)"]] as const) {
      const refused = kernel.signalProcess(41, 15).catch((error: Error) => error.message);
      worker.simulateMessage({
        type: "computer_answer", requestId: worker.lastMessage("computer_request").requestId, pieces: [], end,
      });
      expect(await refused).toBe(answer);
    }
  });

  it("mutates files through the VFS-owning worker with lossless snapshots", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((r) => setTimeout(r, 0));
    const w = MockWorker.instances[0]!;
    w.simulateMessage({ type: "ready" });
    await initPromise;

    const original = new Uint8Array([9, 8, 7]);
    const writePromise = kernel.writeFileToVfs("/php-src/generated.php", original, 0o640);
    await new Promise((r) => setTimeout(r, 0));
    const write = w.lastMessage("computer_request");
    expect(readComputerRequest(write)).toEqual({
      kind: COMPUTER_REQUEST.writeFile, name: "/php-src/generated.php", values: [0o640, 3, 0, 1], body: original,
    });
    w.simulateMessage({ type: "computer_answer", requestId: write.requestId, pieces: [], end: 0 });
    await writePromise;

    const snapshotPromise = internals(kernel).readFileSnapshotFromVfs("/php-src/generated.php");
    await new Promise((r) => setTimeout(r, 0));
    w.simulateMessage({
      type: "computer_answer",
      requestId: w.lastMessage("computer_request").requestId,
      pieces: [describeFile(0o100751, 2), new Uint8Array([1, 2])],
      end: 0,
    });
    expect(await snapshotPromise).toEqual({ data: new Uint8Array([1, 2]), mode: 0o751 });

    const unlinkPromise = kernel.unlinkFileFromVfs("/php-src/generated.php");
    await new Promise((r) => setTimeout(r, 0));
    const unlink = w.lastMessage("computer_request");
    expect(readComputerRequest(unlink)).toMatchObject({ kind: COMPUTER_REQUEST.removeFile, name: "/php-src/generated.php" });
    w.simulateMessage({ type: "computer_answer", requestId: unlink.requestId, pieces: [], end: 0 });
    expect(await unlinkPromise).toBe(true);
  });

  it("rejects rootfs export before the kernel worker is initialized", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();

    await expect(internals(kernel).exportRootfsImage()).rejects.toThrow(
      "rootfs export requires an initialized kernel",
    );
    expect(MockWorker.instances).toHaveLength(0);
    await expect(kernel.destroy()).resolves.toBeUndefined();
  });

  it("returns the exact rootfs bytes supplied by the worker", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const exportPromise = internals(kernel).exportRootfsImage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const request = worker.lastMessage("export_rootfs_image");
    expect(request).toMatchObject({ type: "export_rootfs_image" });
    const expected = new Uint8Array([0, 255, 7, 91]);
    worker.simulateMessage({
      type: "response",
      requestId: request.requestId,
      result: expected,
    });

    const actual = await exportPromise;
    expect(actual).toBe(expected);
    expect(actual).toEqual(new Uint8Array([0, 255, 7, 91]));
  });

  it("fails closed for malformed and rejected rootfs export responses", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const malformedPromise = internals(kernel).exportRootfsImage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const malformed = worker.lastMessage("export_rootfs_image");
    worker.simulateMessage({
      type: "response",
      requestId: malformed.requestId,
      result: [1, 2, 3],
    });
    await expect(malformedPromise).rejects.toThrow(
      "kernel worker returned an invalid rootfs image",
    );

    const rejectedPromise = internals(kernel).exportRootfsImage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const rejected = worker.lastMessage("export_rootfs_image");
    worker.simulateMessage({
      type: "response",
      requestId: rejected.requestId,
      result: null,
      error: "rootfs export is already in progress",
    });
    await expect(rejectedPromise).rejects.toThrow(
      "rootfs export is already in progress",
    );
  });

  it("keeps concurrent rootfs export responses paired to their requests", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const first = internals(kernel).exportRootfsImage();
    const second = internals(kernel).exportRootfsImage();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const requests = worker.sent
      .map(({ data }) => data)
      .filter((message) => message?.type === "export_rootfs_image");
    expect(requests).toHaveLength(2);

    worker.simulateMessage({
      type: "response",
      requestId: requests[1].requestId,
      result: null,
      error: "rootfs export is already in progress",
    });
    worker.simulateMessage({
      type: "response",
      requestId: requests[0].requestId,
      result: new Uint8Array([4, 2]),
    });

    await expect(first).resolves.toEqual(new Uint8Array([4, 2]));
    await expect(second).rejects.toThrow(
      "rootfs export is already in progress",
    );
  });

  describe("fetchInKernel", () => {
    async function bootedKernel() {
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer();
      const bootPromise = startWith(kernel, "/init");
      await new Promise((r) => setTimeout(r, 0));
      const w = MockWorker.instances[0]!;
      w.simulateMessage({ type: "ready" });
      await new Promise((r) => setTimeout(r, 0));
      const spawn = w.lastMessage("run_program");
      w.simulateMessage({ type: "response", requestId: spawn.requestId, result: 100 });
      await bootPromise;
      return { kernel, worker: w };
    }

    it("emits an http_request message with the right shape", async () => {
      const { kernel, worker } = await bootedKernel();

      const fetchPromise = kernel.fetchInKernel(8080, {
        method: "GET",
        url: "/foo?bar=1",
        headers: { Host: "x" },
        body: null,
      });

      await new Promise((r) => setTimeout(r, 0));
      const msg = worker.lastMessage("http_request");
      expect(msg).toBeDefined();
      expect(msg.port).toBe(8080);
      expect(msg.request).toEqual({
        method: "GET",
        url: "/foo?bar=1",
        headers: { Host: "x" },
        body: null,
      });
      expect(typeof msg.requestId).toBe("number");

      // Reply with a parsed response.
      const response: HttpResponse = {
        status: 201,
        headers: { "X-Origin": "kernel" },
        body: new TextEncoder().encode("ok"),
      };
      worker.simulateMessage({
        type: "response",
        requestId: msg.requestId,
        result: response,
      });

      const got = await fetchPromise;
      expect(got.status).toBe(201);
      expect(got.headers).toEqual({ "X-Origin": "kernel" });
      expect(new TextDecoder().decode(got.body)).toBe("ok");
    });

    it("forwards a custom timeout in the message", async () => {
      const { kernel, worker } = await bootedKernel();

      const p = kernel.fetchInKernel(
        9000,
        { method: "GET", url: "/", headers: {}, body: null },
        { timeoutMs: 1234 },
      );
      await new Promise((r) => setTimeout(r, 0));
      const msg = worker.lastMessage("http_request");
      expect(msg.timeoutMs).toBe(1234);
      worker.simulateMessage({
        type: "response",
        requestId: msg.requestId,
        result: { status: 200, headers: {}, body: new Uint8Array(0) },
      });
      await p; // settle
    });

    it("rejects when the worker reports an error for the request", async () => {
      const { kernel, worker } = await bootedKernel();

      const fetchPromise = kernel.fetchInKernel(8080, {
        method: "GET",
        url: "/",
        headers: {},
        body: null,
      });

      await new Promise((r) => setTimeout(r, 0));
      const msg = worker.lastMessage("http_request");
      worker.simulateMessage({
        type: "response",
        requestId: msg.requestId,
        result: null,
        error: "No in-kernel listener for port 8080",
      });

      await expect(fetchPromise).rejects.toThrow(/No in-kernel listener/);
    });

    it("each call uses a fresh requestId", async () => {
      const { kernel, worker } = await bootedKernel();

      const a = kernel.fetchInKernel(8080, {
        method: "GET", url: "/a", headers: {}, body: null,
      });
      const b = kernel.fetchInKernel(8080, {
        method: "GET", url: "/b", headers: {}, body: null,
      });
      await new Promise((r) => setTimeout(r, 0));

      const httpReqs = worker.sent
        .map((m) => m.data)
        .filter((d: any) => d?.type === "http_request");
      expect(httpReqs).toHaveLength(2);
      const ids = new Set(httpReqs.map((r: any) => r.requestId));
      expect(ids.size).toBe(2);

      // Resolve in reversed order — verifies ID-based correlation.
      worker.simulateMessage({
        type: "response",
        requestId: (httpReqs[1] as any).requestId,
        result: { status: 200, headers: {}, body: new TextEncoder().encode("B") },
      });
      worker.simulateMessage({
        type: "response",
        requestId: (httpReqs[0] as any).requestId,
        result: { status: 200, headers: {}, body: new TextEncoder().encode("A") },
      });
      const [respA, respB] = await Promise.all([a, b]);
      expect(new TextDecoder().decode(respA.body)).toBe("A");
      expect(new TextDecoder().decode(respB.body)).toBe("B");
    });
  });

  it("rejects outstanding browser filesystem and HTTP requests after realm shutdown", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialized = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initialized;
    const settled = vi.fn();
    const requests = [
      kernel.readFileFromVfs("/pending"),
      kernel.fetchInKernel(80, { method: "GET", url: "/pending", headers: {}, body: new Uint8Array() }),
    ];
    for (const request of requests) {
      void request.then(() => settled("unexpected success"), error => settled(error));
    }

    const destroyed = kernel.destroy();
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    const sentWhileClosing = worker.sent.length;
    const duringShutdown = Promise.allSettled([
      kernel.readFileFromVfs("/during-destroy"),
      kernel.fetchInKernel(80, { method: "GET", url: "/during-destroy", headers: {}, body: null }),
    ]);
    expect(worker.sent).toHaveLength(sentWhileClosing);
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await destroyed;
    for (const result of await duringShutdown) {
      expect(result.status).toBe("rejected");
      if (result.status === "rejected") expect(result.reason.message).toBe("kernel host is not accepting requests");
    }

    await vi.waitFor(() => expect(settled).toHaveBeenCalledTimes(2), { timeout: 500 });
    for (const [error] of settled.mock.calls) {
      expect(error).toBeInstanceOf(Error);
      expect(error.message).toBe("kernel host destroyed");
    }
    expect(worker.terminated).toBe(true);
    const sent = worker.sent.length;
    await expect(kernel.readFileFromVfs("/after-destroy")).rejects.toThrow("rootfs read requires an initialized kernel");
    await expect(kernel.fetchInKernel(80, { method: "GET", url: "/after-destroy", headers: {}, body: null }))
      .rejects.toThrow("kernel host is not accepting requests");
    expect(worker.sent).toHaveLength(sent);
  });

  it("destroy() terminates the worker after graceful generation detach", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const bootPromise = startWith(kernel, "/init");
    await new Promise((r) => setTimeout(r, 0));
    const w = MockWorker.instances[0]!;
    w.simulateMessage({ type: "ready" });
    await new Promise((r) => setTimeout(r, 0));
    const spawn = w.lastMessage("run_program");
    w.simulateMessage({ type: "response", requestId: spawn.requestId, result: 100 });
    await bootPromise;

    const owner = internals(kernel).getOwnedJobLifetime();
    expect(owner.closed).toBe(false);
    const destroyPromise = kernel.destroy();
    await new Promise((r) => setTimeout(r, 0));
    const destroyMsg = w.lastMessage("destroy");
    expect(destroyMsg).toBeDefined();
    w.simulateMessage({
      type: "response",
      requestId: destroyMsg.requestId,
      result: { gracefulDetachComplete: true },
    });
    await destroyPromise;
    expect(w.terminated).toBe(true);
    expect(owner.closed).toBe(true);
    expect(kernel.getPersistenceShutdownFailure()).toBeNull();
  });

  it("uses worker-realm termination after incomplete graceful detach", async () => {
    const diagnostics: string[] = [];
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer({
      onHostDiagnostic: (diagnostic) => diagnostics.push(diagnostic.message),
    });
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((r) => setTimeout(r, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initPromise;

    const memory = new SharedArrayBuffer(WASM_PAGE_SIZE);
    (
      internals(kernel) as unknown as {
        handleWorkerMessage(message: unknown): void;
      }
    ).handleWorkerMessage({
      type: "fb_bind",
      pid: 41,
      generation: 1,
      addr: 0,
      len: WASM_PAGE_SIZE,
      w: 128,
      h: 128,
      stride: 512,
      fmt: "BGRA32",
      pixels: memory,
    });

    const destroyPromise = kernel.destroy();
    await new Promise((r) => setTimeout(r, 0));
    const destroyMsg = worker.lastMessage("destroy");
    worker.simulateMessage({
      type: "response",
      requestId: destroyMsg.requestId,
      result: { gracefulDetachComplete: false },
    });
    await destroyPromise;

    expect(worker.terminated).toBe(true);
    expect(internals(kernel).framebuffers.get(41)?.hostBuffer?.buffer).toBeUndefined();
    expect(internals(kernel).framebuffers.get(41)).toBeUndefined();
    expect(diagnostics).toEqual([
      expect.stringContaining("incomplete graceful generation detach"),
    ]);
  });

  it("asks for the output of a terminal when somebody listens, and gives it before the end", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const start = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await start;
    const spawned = kernel.spawn("/bin/sh", ["sh"], { pty: true });
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("run_program").requestId, result: 41 });
    const { exit } = await spawned;
    const seen: unknown[] = [];
    void exit.then((status) => seen.push(status));
    kernel.onPtyOutput(41, (data) => seen.push(...data));
    const hear = worker.lastMessage("hear_terminal");
    expect(hear).toMatchObject({ pid: 41 });
    // It has ended before the kernel Worker saw the request.
    worker.simulateMessage({ type: "exit", pid: 41, status: 7 });
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(seen).toEqual([]);
    worker.simulateMessage({ type: "pty_output", pid: 41, data: new Uint8Array([1, 2]) });
    worker.simulateMessage({ type: "response", requestId: hear.requestId, result: undefined });
    expect(await exit).toBe(7);
    expect(seen).toEqual([1, 2, 7]);
  });

  it("stops syscall trace polling when the browser kernel host is destroyed", async () => {
    vi.useFakeTimers();
    try {
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer();
      const testable = internals(kernel) as unknown as {
        workerStarted: boolean;
        initialized: boolean;
        kernelWorkerHandle: MockWorker;
        request(): Promise<{ gracefulDetachComplete: true }>;
      };
      const worker = new MockWorker("mock://kernel");
      testable.workerStarted = true;
      testable.initialized = true;
      testable.kernelWorkerHandle = worker;
      testable.request = vi.fn(async () => ({ gracefulDetachComplete: true }));
      const unsubscribe = internals(kernel).subscribeSyscalls(vi.fn());

      expect(vi.getTimerCount()).toBe(1);
      await kernel.destroy();
      expect(vi.getTimerCount()).toBe(0);

      const messageCount = worker.sent.length;
      unsubscribe();
      expect(worker.sent).toHaveLength(messageCount);
    } finally {
      vi.useRealTimers();
    }
  });

  it("allows worker cleanup to finish beyond the old two-second deadline", async () => {
    vi.useFakeTimers();
    try {
      const diagnostics: string[] = [];
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer({
        onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message),
      });
      const testable = internals(kernel) as unknown as {
        workerStarted: boolean;
        initialized: boolean;
        kernelWorkerHandle: MockWorker;
        request(): Promise<{ gracefulDetachComplete: true }>;
      };
      const worker = new MockWorker("mock://kernel");
      testable.workerStarted = true;
      testable.initialized = true;
      testable.kernelWorkerHandle = worker;
      testable.request = vi.fn(() => new Promise(resolve => {
        setTimeout(() => resolve({ gracefulDetachComplete: true }), 3_500);
      }));

      const destroyed = kernel.destroy();
      await vi.advanceTimersByTimeAsync(2_000);
      expect(worker.terminated).toBe(false);
      await vi.advanceTimersByTimeAsync(1_500);
      await destroyed;
      expect(worker.terminated).toBe(true);
      expect(diagnostics).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("bounds graceful destroy wait before terminating the worker realm", async () => {
    vi.useFakeTimers();
    try {
      const diagnostics: string[] = [];
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer({
        onHostDiagnostic: (diagnostic) => diagnostics.push(diagnostic.message),
      });
      const testable = internals(kernel) as unknown as {
        workerStarted: boolean;
        initialized: boolean;
        kernelWorkerHandle: { terminated: boolean; terminate(): void };
        pendingRequests: Map<number, unknown>;
        request(): Promise<never>;
      };
      const worker = new MockWorker("mock://kernel");
      testable.workerStarted = true;
      testable.initialized = true;
      testable.kernelWorkerHandle = worker;
      testable.pendingRequests.set(99, { resolve: vi.fn(), reject: vi.fn() });
      testable.request = vi.fn(() => new Promise<never>(() => {}));

      const destroyPromise = kernel.destroy();
      await vi.advanceTimersByTimeAsync(15_000);
      await destroyPromise;

      expect(worker.terminated).toBe(true);
      expect(testable.pendingRequests.size).toBe(0);
      expect(diagnostics).toEqual([
        expect.stringContaining("timed out after 15000ms"),
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears browser aliases when worker termination itself throws", async () => {
    const diagnostics: string[] = [];
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer({
      onHostDiagnostic: (diagnostic) => diagnostics.push(diagnostic.message),
    });
    const testable = internals(kernel) as unknown as {
      workerStarted: boolean;
      initialized: boolean;
      kernelWorkerHandle: MockWorker;
      pendingRequests: Map<number, unknown>;
      request(): Promise<{ gracefulDetachComplete: true }>;
    };
    const worker = new MockWorker("mock://kernel");
    worker.terminate = () => {
      throw new Error("injected terminate failure");
    };
    testable.workerStarted = true;
    testable.initialized = true;
    testable.kernelWorkerHandle = worker;
    testable.pendingRequests.set(99, { resolve: vi.fn(), reject: vi.fn() });
    testable.request = vi.fn(async () => ({
      gracefulDetachComplete: true,
    }));

    await kernel.destroy();

    expect(testable.pendingRequests.size).toBe(0);
    expect(diagnostics).toEqual([
      expect.stringContaining(
        "kernel-worker realm termination failed: injected terminate failure",
      ),
    ]);
  });

  it("a computer destroyed while it starts makes no Workers and holds no lease", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const options = {
      from: { file: {} as FileSystemFileHandle }, kernel: new ArrayBuffer(8), savedComputer: { name: "destroyed-start" },
    };
    // Each time a little later in the start: in the same turn, then after some of its steps.
    for (let turns = 0; turns < 12; turns++) {
      const computer = new BrowserComputer();
      const start = computer.start(options).then(() => "started", (error: Error) => error.message);
      for (let turn = 0; turn < turns && MockWorker.instances.length === 0; turn++) await Promise.resolve();
      if (MockWorker.instances.length > 0) {
        expect(turns).toBeGreaterThan(2);
        MockWorker.instances[0]!.simulateMessage({ type: "ready" });
        return;
      }
      await computer.destroy();
      expect(held.size).toBe(0);
      expect(await start).toBe("kernel host destroyed");
      expect(MockWorker.instances).toHaveLength(0);
    }
  });

  it("holds a persistent journal lease until its worker realm terminates", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const options = {
      from: { file: {} as FileSystemFileHandle }, kernel: new ArrayBuffer(8), savedComputer: { name: "journal-lease-probe" },
    };
    const first = new BrowserComputer();
    const initialBoot = first.start(options);
    await expect(first.start({
      ...options,
      savedComputer: { name: "other-journal-lease-probe" },
    })).rejects.toThrow("already running");
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const firstWorker = MockWorker.instances[0]!;
    firstWorker.simulateMessage({ type: "ready" });
    await initialBoot;
    await expect(first.start(options)).rejects.toThrow("already running");

    const competing = new BrowserComputer();
    const competingOptions = { ...options, savedComputer: { ...options.savedComputer, lock: "other-journal-lease-computer" } };
    await expect(internals(competing).start(competingOptions)).rejects.toThrow("journal is already open");
    expect(MockWorker.instances).toHaveLength(1);

    const testable = internals(first) as unknown as {
      initialized: boolean;
      workerStarted: boolean;
      request(): Promise<{ gracefulDetachComplete: true }>;
    };
    testable.request = vi.fn(async () => ({ gracefulDetachComplete: true }));
    firstWorker.terminate = () => { throw new Error("injected terminate failure"); };
    await first.destroy();
    expect(testable.workerStarted).toBe(true);
    expect(internals(first).hasUnconfirmedKernelQuiescence()).toBe(true);
    await expect(internals(competing).start(competingOptions)).rejects.toThrow("journal is already open");

    firstWorker.terminate = () => { firstWorker.terminated = true; };
    await first.destroy();
    expect(testable.workerStarted).toBe(false);
    expect(internals(first).hasUnconfirmedKernelQuiescence()).toBe(false);
    expect(held.size).toBe(0);

    const retry = internals(competing).start(competingOptions);
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(2));
    MockWorker.instances[1]!.simulateMessage({ type: "ready" });
    await retry;
    (internals(competing) as unknown as { request(): Promise<{ gracefulDetachComplete: true }> }).request =
      vi.fn(async () => ({ gracefulDetachComplete: true }));
    await competing.destroy();
    expect(held.size).toBe(0);

    const failed = new BrowserComputer();
    const failedBoot = failed.start(options);
    const failedBootRejection = expect(failedBoot).rejects.toThrow("injected initialization failure");
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(3));
    const failedWorker = MockWorker.instances[2]!;
    const rejectedCleanup = vi.fn(async () => { throw new Error("injected storage close failure"); });
    (internals(failed) as unknown as { request(): Promise<unknown> }).request = rejectedCleanup;
    failedWorker.simulateMessage({ type: "init_error", error: "injected initialization failure" });
    await failedBootRejection;
    expect(rejectedCleanup).toHaveBeenCalledOnce();
    expect(internals(failed).hasUnconfirmedKernelQuiescence()).toBe(true);
    expect(held.size).toBe(2);
  });

  it("retains initialization ownership without assuming partial storage is closed", async () => {
    for (const outcome of ["ordinary", "fatal"] as const) {
      const held = stubPersistenceWebLocks();
      const BrowserComputer = await loadBrowserComputer();
      const name = `failed-init-${outcome}`;
      const kernel = new BrowserComputer();
      const initialization = kernel.start({
        from: { file: {} as FileSystemFileHandle },
        kernel: new ArrayBuffer(8),
        savedComputer: { name },
      });
      const rejection = expect(initialization).rejects.toThrow(outcome === "fatal" ? "injected fatal init" : "injected partial init");
      await vi.waitFor(() => expect(MockWorker.instances.some(worker => worker.lastMessage("init")?.savedComputer?.name === name)).toBe(true));
      const worker = MockWorker.instances[MockWorker.instances.length - 1]!;
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
      expect(held.size).toBe(2);
      const rejectedCleanup = vi.fn(async () => { throw new Error("injected storage close failure"); });
      (internals(kernel) as unknown as { request(): Promise<unknown> }).request = rejectedCleanup;
      worker.simulateMessage(outcome === "fatal" ? { type: "kernel_fatal", error: "injected fatal init" }
        : { type: "init_error", error: "injected partial init" });
      await rejection;
      expect(rejectedCleanup).toHaveBeenCalledTimes(outcome === "ordinary" ? 1 : 0);
      expect(worker.terminated).toBe(true);
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
      expect(held.size).toBe(2);
      await expect(kernel.start({
        from: { file: {} as FileSystemFileHandle },
        kernel: new ArrayBuffer(8),
        savedComputer: { name },
      })).rejects.toThrow("already running");
      const competing = new BrowserComputer();
      await expect(internals(competing).start({
        from: { file: {} as FileSystemFileHandle },
        kernel: new ArrayBuffer(8),
        savedComputer: { name, lock: `${name}-other` },
      })).rejects.toThrow("journal is already open");
    }
  });

  it("releases failed-init ownership only after acknowledged storage closure", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const name = "acknowledged-init";
    const options = {
      from: { file: {} as FileSystemFileHandle }, kernel: new ArrayBuffer(8), savedComputer: { name },
    };
    const initialization = kernel.start(options);
    const rejected = expect(initialization).rejects.toThrow("injected initialization refusal");
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "init_error", error: "injected initialization refusal" });
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    expect(held.size).toBe(2);
    expect(worker.terminated).toBe(false);
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await rejected;
    expect(worker.terminated).toBe(true);
    expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(false);
    expect(held.size).toBe(0);

    const retry = kernel.start(options);
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(2));
    const successor = MockWorker.instances[1]!;
    successor.simulateMessage({ type: "ready" });
    await retry;
    worker.simulateMessage({ type: "init_error", error: "late old initialization error" });
    worker.simulateMessage({ type: "kernel_fatal", error: "late old fatal error" });
    expect(held.size).toBe(2);
    expect(successor.terminated).toBe(false);
    (internals(kernel) as unknown as { request(): Promise<unknown> }).request =
      vi.fn(async () => ({ gracefulDetachComplete: true }));
    await kernel.destroy();
    expect(held.size).toBe(0);
  });

  it("retains failed-init ownership after a malformed close acknowledgement", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const name = "malformed-init";
    const initialization = kernel.start({
      from: { file: {} as FileSystemFileHandle },
      kernel: new ArrayBuffer(8),
      savedComputer: { name },
    });
    const rejected = expect(initialization).rejects.toThrow("injected initialization refusal");
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "init_error", error: "injected initialization refusal" });
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId, result: {} });
    await rejected;
    expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
    expect(held.size).toBe(2);
  });

  it("retains failed-init ownership after timeout and a late close acknowledgement", async () => {
    vi.useFakeTimers();
    try {
      const held = stubPersistenceWebLocks();
      const BrowserComputer = await loadBrowserComputer();
      const kernel = new BrowserComputer();
      const name = "timed-out-init";
      const initialization = kernel.start({
        from: { file: {} as FileSystemFileHandle },
        kernel: new ArrayBuffer(8),
        savedComputer: { name },
      });
      const rejected = expect(initialization).rejects.toThrow("injected initialization refusal");
      await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
      const worker = MockWorker.instances[0]!;
      worker.simulateMessage({ type: "init_error", error: "injected initialization refusal" });
      await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
      const requestId = worker.lastMessage("destroy").requestId;
      await vi.advanceTimersByTimeAsync(PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS);
      await rejected;
      worker.simulateMessage({ type: "response", requestId, result: { gracefulDetachComplete: true } });
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
      expect(held.size).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("retains a journal lease when browser destroy times out without storage acknowledgement", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const options = {
      from: { file: {} as FileSystemFileHandle }, kernel: new ArrayBuffer(8), savedComputer: { name: "timed-out-journal" },
    };
    const kernel = new BrowserComputer();
    const initialization = kernel.start(options);
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initialization;

    vi.useFakeTimers();
    try {
      let lateResponse!: (value: unknown) => void;
      const testable = internals(kernel) as unknown as { request(): Promise<unknown> };
      testable.request = vi.fn(() => new Promise((resolve) => { lateResponse = resolve; }));
      const destruction = kernel.destroy();
      await vi.advanceTimersByTimeAsync(2_000);
      expect(worker.terminated).toBe(false);
      await vi.advanceTimersByTimeAsync(PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS - 2_000);
      await destruction;
      expect(worker.terminated).toBe(true);
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
      expect(held.has("kandelo-rootfs-journal:timed-out-journal")).toBe(true);

      lateResponse({ gracefulDetachComplete: true });
      await Promise.resolve();
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(true);
      await expect(kernel.start(options)).rejects.toThrow("already running");
      const competing = new BrowserComputer();
      await expect(internals(competing).start({ ...options, savedComputer: { ...options.savedComputer, lock: "other-timed-out-computer" } })).rejects.toThrow("journal is already open");
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps persistent browser ownership until delayed storage shutdown is acknowledged", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialization = kernel.start({
      from: { file: {} as FileSystemFileHandle },
      kernel: new ArrayBuffer(8),
      savedComputer: { name: "delayed-storage" },
    });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready" });
    await initialization;
    vi.useFakeTimers();
    try {
      const testable = internals(kernel) as unknown as { request(): Promise<unknown> };
      testable.request = () => new Promise((resolve) => setTimeout(() => resolve({ gracefulDetachComplete: true }), 2_500));
      const destruction = kernel.destroy();
      await vi.advanceTimersByTimeAsync(2_001);
      expect(worker.terminated).toBe(false);
      expect(held.has("kandelo-rootfs-journal:delayed-storage")).toBe(true);
      await vi.advanceTimersByTimeAsync(499);
      await destruction;
      expect(worker.terminated).toBe(true);
      expect(held.size).toBe(0);
      expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(false);
      expect(kernel.getPersistenceShutdownFailure()).toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it("shares a page computer lease with its kernel and blocks another journal namespace", async () => {
    const held = stubPersistenceWebLocks();
    const { acquireBrowserPersistenceComputerLease } = await import("../src/owner/browser/persistence-computer-lease");
    const BrowserComputer = await loadBrowserComputer();
    const lease = await acquireBrowserPersistenceComputerLease("shared-computer");
    const options = {
      from: { file: {} as FileSystemFileHandle }, kernel: new ArrayBuffer(8), savedComputer: { name: "first-computer-journal", lock: lease },
    };
    const first = new BrowserComputer();
    const initialization = internals(first).start(options);
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    MockWorker.instances[0]!.simulateMessage({ type: "ready" });
    await initialization;
    await expect(lease()).rejects.toThrow("still owned by a kernel");

    const competing = new BrowserComputer();
    const otherJournal = { ...options, savedComputer: { name: "second-computer-journal", lock: "shared-computer" } };
    await expect(internals(competing).start(otherJournal)).rejects.toThrow("computer is already running");
    expect(MockWorker.instances).toHaveLength(1);
    (internals(first) as unknown as { request(): Promise<{ gracefulDetachComplete: true }> }).request =
      vi.fn(async () => ({ gracefulDetachComplete: true }));
    await first.destroy();
    await expect(internals(competing).start(otherJournal)).rejects.toThrow("computer is already running");
    await lease();

    const retry = internals(competing).start(otherJournal);
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(2));
    MockWorker.instances[1]!.simulateMessage({ type: "ready" });
    await retry;
    (internals(competing) as unknown as { request(): Promise<{ gracefulDetachComplete: true }> }).request =
      vi.fn(async () => ({ gracefulDetachComplete: true }));
    await competing.destroy();
    expect(held.size).toBe(0);
  });

  it("does not let an old kernel claim release a newer computer lease claim", async () => {
    const held = stubPersistenceWebLocks();
    const { acquireBrowserPersistenceComputerLease, claimBrowserPersistenceComputerLease } =
      await import("../src/owner/browser/persistence-computer-lease");
    const lease = await acquireBrowserPersistenceComputerLease("claim-generation");
    const releaseOldClaim = claimBrowserPersistenceComputerLease(lease);
    releaseOldClaim();
    const releaseNewClaim = claimBrowserPersistenceComputerLease(lease);
    releaseOldClaim();
    await expect(lease()).rejects.toThrow("still owned by a kernel");
    releaseNewClaim();
    await lease();
    expect(held.size).toBe(0);
  });

  it("releases a journal lease after an acknowledged storage close with other teardown errors", async () => {
    const held = stubPersistenceWebLocks();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialization = kernel.start({
      from: { file: {} as FileSystemFileHandle },
      kernel: new ArrayBuffer(8),
      savedComputer: { name: "acknowledged-journal" },
    });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    MockWorker.instances[0]!.simulateMessage({ type: "ready" });
    await initialization;
    const testable = internals(kernel) as unknown as { request(): Promise<unknown> };
    testable.request = vi.fn(async () => ({
      gracefulDetachComplete: false,
      persistenceSyncFailure: "injected sync failure",
    }));
    await kernel.destroy();
    expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(false);
    expect(kernel.getPersistenceShutdownFailure()).toBe("injected sync failure");
    expect(held.size).toBe(0);
  });

  it("drops framebuffer pixel mirrors on clean and trap exits", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const dispatch = (
      internals(kernel) as unknown as {
        handleWorkerMessage(message: unknown): void;
      }
    ).handleWorkerMessage.bind(internals(kernel));

    for (const [pid, status] of [[41, 0], [42, -1]] as const) {
      const memory = new SharedArrayBuffer(WASM_PAGE_SIZE);
      dispatch({
        type: "fb_bind",
        pid,
        generation: pid,
        addr: 0,
        len: WASM_PAGE_SIZE,
        w: 128,
        h: 128,
        stride: 512,
        fmt: "BGRA32",
        pixels: memory,
      });
      expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBe(memory);
      expect(internals(kernel).framebuffers.get(pid)).toBeDefined();

      dispatch({ type: "exit", pid, generation: pid, status });
      expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBeUndefined();
      expect(internals(kernel).framebuffers.get(pid)).toBeUndefined();
    }
  });

  it("keeps an exec successor when stale framebuffer messages arrive", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const worker = new MockWorker("mock://kernel");
    (
      internals(kernel) as unknown as { kernelWorkerHandle: MockWorker }
    ).kernelWorkerHandle = worker;
    const dispatch = (
      internals(kernel) as unknown as {
        handleWorkerMessage(message: unknown): void;
      }
    ).handleWorkerMessage.bind(internals(kernel));
    const pid = 41;
    const oldMemory = new SharedArrayBuffer(WASM_PAGE_SIZE);
    const successorMemory = new SharedArrayBuffer(WASM_PAGE_SIZE);

    const bind = (
      generation: number,
      memory: SharedArrayBuffer,
    ) => dispatch({
      type: "fb_bind",
      pid,
      generation,
      addr: 64,
      len: 1024,
      w: 16,
      h: 16,
      stride: 64,
      fmt: "BGRA32",
      pixels: memory,
    });
    bind(1, oldMemory);
    bind(2, successorMemory);

    // WHY: exec preserves the PID. Queued teardown from generation 1 must
    // never clear or reinstall its alias after generation 2 is visible.
    bind(1, oldMemory);
    dispatch({ type: "fb_unbind", pid, generation: 1 });
    dispatch({ type: "exit", pid, generation: 1, status: 0 });
    dispatch({
      type: "fb_release_generation",
      requestId: 73,
      pid,
      generation: 1,
    });

    expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBe(successorMemory);
    expect(internals(kernel).framebuffers.get(pid)).toBeDefined();
    expect(worker.lastMessage("fb_release_generation_ack")).toEqual({
      type: "fb_release_generation_ack",
      requestId: 73,
    });

    dispatch({
      type: "fb_release_generation",
      requestId: 74,
      pid,
      generation: 2,
    });
    expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBeUndefined();
    expect(internals(kernel).framebuffers.get(pid)).toBeUndefined();
    expect(worker.lastMessage("fb_release_generation_ack")).toEqual({
      type: "fb_release_generation_ack",
      requestId: 74,
    });

    // A bind from the just-released generation can be queued around teardown.
    // Keep a short terminal tombstone until the worker observes the ACK.
    bind(2, successorMemory);
    expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBeUndefined();
    expect(internals(kernel).framebuffers.get(pid)).toBeUndefined();
    expect(
      (
        internals(kernel) as unknown as {
          fbGenerationByPid: Map<
            number,
            { generation: number; released: boolean }
          >;
        }
      ).fbGenerationByPid.get(pid),
    ).toEqual({ generation: 2, released: true });

    dispatch({ type: "fb_forget_generation", pid, generation: 2 });
    expect(
      (
        internals(kernel) as unknown as {
          fbGenerationByPid: Map<number, unknown>;
        }
      ).fbGenerationByPid.has(pid),
    ).toBe(false);
  });

  it("allows an ordinary same-generation framebuffer reopen after unbind", async () => {
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const dispatch = (
      internals(kernel) as unknown as {
        handleWorkerMessage(message: unknown): void;
      }
    ).handleWorkerMessage.bind(internals(kernel));
    const pid = 51;
    const memory = new SharedArrayBuffer(WASM_PAGE_SIZE);
    const bind = () => dispatch({
      type: "fb_bind",
      pid,
      generation: 3,
      addr: 64,
      len: 1024,
      w: 16,
      h: 16,
      stride: 64,
      fmt: "BGRA32",
      pixels: memory,
    });

    bind();
    dispatch({ type: "fb_unbind", pid, generation: 3 });
    expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBeUndefined();
    bind();
    expect(internals(kernel).framebuffers.get(pid)?.hostBuffer?.buffer).toBe(memory);
  });

  it("does not attach unused PCM memory when user activation primes the audio clock", async () => {
    const audio = browserAudioGlobals();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialized = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    await initialized;
    expect(internals(kernel).getAudioState()).toBe("unprepared");
    expect(audio.AudioContextCtor).not.toHaveBeenCalled();
    const resumed = kernel.resumeAudio();
    expect(audio.context.resume).toHaveBeenCalledOnce();
    await resumed;
    expect(internals(kernel).getAudioState()).toBe("running");
    expect(audio.addModule).not.toHaveBeenCalled();
    expect(audio.AudioWorkletNodeCtor).not.toHaveBeenCalled();
    const destroyed = kernel.destroy();
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await destroyed;
    expect(audio.context.suspend).toHaveBeenCalledOnce();
    expect(audio.node.port.postMessage).not.toHaveBeenCalled();
    expect(audio.AudioWorkletNodeCtor).not.toHaveBeenCalled();
    expect(worker.terminated).toBe(true);
  });

  it("automatically binds later guest demand even without UI activity subscribers", async () => {
    const audio = browserAudioGlobals();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialized = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    await initialized;
    const unsubscribe = internals(kernel).onAudioActivityChange(() => {});
    unsubscribe();
    await kernel.resumeAudio();
    expect(audio.AudioWorkletNodeCtor).not.toHaveBeenCalled();
    worker.simulateMessage({ type: "audio_activity" });
    await vi.waitFor(() => expect(audio.AudioWorkletNodeCtor).toHaveBeenCalledOnce());
    expect(audio.AudioContextCtor).toHaveBeenCalledOnce();
    expect(audio.context.resume).toHaveBeenCalledOnce();
    expect(internals(kernel).getAudioActivity()).toBe(true);
    expect(internals(kernel).getAudioState()).toBe("running");
    const destroyed = kernel.destroy();
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await destroyed;
    expect(audio.node.port.postMessage.mock.calls.filter(([message]) => message.type === "detach")).toHaveLength(1);
  });

  it("forwards the PCM connection without receiving kernel memory", async () => {
    const audio = browserAudioGlobals();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer({}, {
      audioWorkletUrl: "/assets/kandelo-pcm-output.js",
    });
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    const pcmPort = { close: vi.fn() };

    worker.simulateMessage({ type: "ready", pcmPort });
    expect(internals(kernel).getAudioActivity()).toBe(false);
    worker.simulateMessage({ type: "audio_activity" });
    await initPromise;
    await vi.waitFor(() => {
      expect(internals(kernel).getAudioState()).toBe("suspended");
    });

    expect(audio.AudioContextCtor).toHaveBeenCalledOnce();
    expect(audio.addModule).toHaveBeenCalledWith(
      "/assets/kandelo-pcm-output.js",
    );
    expect(audio.AudioWorkletNodeCtor).toHaveBeenCalledWith(
      audio.context,
      "kandelo-pcm-output",
      expect.any(Object),
    );
    expect(audio.nodeOptions?.processorOptions.buffer).toBeUndefined();
    expect(audio.node.port.postMessage).toHaveBeenCalledWith(
      { type: "attach", port: pcmPort }, [pcmPort],
    );
    expect(internals(kernel).getAudioActivity()).toBe(true);
    expect(audio.node.connect).toHaveBeenCalledWith(audio.context.gain);
    expect(audio.context.gain.connect).toHaveBeenCalledWith(audio.context.destination);
    internals(kernel).setAudioMuted(true);
    expect(audio.context.gain.gain.value).toBe(0);
  });

  it("settles browser PCM before terminating the worker and leaves the shared context open", async () => {
    const audio = browserAudioGlobals();
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initPromise = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({
      type: "ready",
      pcmPort: { close: vi.fn() },
    });
    worker.simulateMessage({ type: "audio_activity" });
    await initPromise;
    await vi.waitFor(() => {
      expect(internals(kernel).getAudioState()).toBe("suspended");
    });
    await kernel.resumeAudio();

    const teardownOrder: string[] = [];
    let finishPcmSettlement!: () => void;
    audio.context.suspend.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          teardownOrder.push("pcm-pipeline-settle");
          finishPcmSettlement = () => {
            audio.context.state = "suspended";
            audio.context.onstatechange?.();
            resolve();
          };
        }),
    );
    audio.context.close.mockImplementationOnce(async () => {
      teardownOrder.push("pcm-context-close");
      audio.context.state = "closed";
      audio.context.onstatechange?.();
    });
    vi.spyOn(worker, "terminate").mockImplementationOnce(() => {
      teardownOrder.push("kernel-worker-terminate");
      worker.terminated = true;
    });

    const destroyPromise = kernel.destroy();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const destroy = worker.lastMessage("destroy");
    worker.simulateMessage({
      type: "response",
      requestId: destroy.requestId,
      result: { gracefulDetachComplete: true },
    });
    // Wait on a monotone observable. settleOutputPipeline bounds its own wait
    // at MAX_OUTPUT_PIPELINE_SETTLE_MS, so polling for exact array equality
    // raced that bound: teardown could advance past the settle step between
    // two polls and the array would never equal the single-element snapshot.
    await vi.waitFor(() => {
      expect(audio.context.suspend).toHaveBeenCalled();
    });
    expect(teardownOrder[0]).toBe("pcm-pipeline-settle");
    expect(audio.context.close).not.toHaveBeenCalled();
    finishPcmSettlement();
    await destroyPromise;

    // [RUNTIME-WORKAROUND: WEBKIT-AUDIOWORKLET-CLOSE-LEAK]
    // The AudioContext is page-wide (PR #1410): closing one per computer
    // leaves a WebCore AudioWorklet rendering thread parked forever on WebKit
    // (a suspected WebKit defect). Teardown suspends the pipeline and
    // unhooks this computer's worklet node, then leaves the context open and
    // suspended for the next computer to reuse.
    expect(teardownOrder).toEqual([
      "pcm-pipeline-settle",
      "kernel-worker-terminate",
    ]);
    expect(audio.context.close).not.toHaveBeenCalled();
    expect(audio.context.state).toBe("suspended");
    expect(audio.node.disconnect).toHaveBeenCalledOnce();
    expect(audio.node.port.close).toHaveBeenCalledOnce();
    expect(internals(kernel).getAudioState()).toBe("unavailable");
  });

  it("invokes native resume in the caller's stack even before worklet module loading completes", async () => {
    const audio = browserAudioGlobals();
    let loaded!: () => void;
    audio.addModule.mockImplementationOnce(() => new Promise<void>(resolve => { loaded = resolve; }));
    const BrowserComputer = await loadBrowserComputer();
    const kernel = new BrowserComputer();
    const initialized = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    worker.simulateMessage({ type: "audio_activity" });
    await initialized;
    const resumed = kernel.resumeAudio();
    expect(audio.context.resume).toHaveBeenCalledOnce();
    expect(audio.AudioWorkletNodeCtor).not.toHaveBeenCalled();
    loaded();
    await resumed;
    expect(audio.AudioWorkletNodeCtor).toHaveBeenCalledOnce();
    expect(internals(kernel).getAudioState()).toBe("running");
  });

  it("permits kernel replacement after confirmed audio memory detach while quarantining context reuse", async () => {
    const audio = browserAudioGlobals();
    const BrowserComputer = await loadBrowserComputer();
    const diagnostics: string[] = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: event => diagnostics.push(event.message) });
    const initialized = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(1));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    worker.simulateMessage({ type: "audio_activity" });
    await initialized;
    await vi.waitFor(() => expect(internals(kernel).getAudioState()).toBe("suspended"));
    let completeResume!: () => void;
    audio.context.resume.mockImplementationOnce(() => new Promise<void>(resolve => {
      completeResume = () => { audio.context.state = "running"; resolve(); };
    }));
    const resume = kernel.resumeAudio().catch(error => error);
    await vi.waitFor(() => expect(audio.context.resume).toHaveBeenCalledOnce());
    const destroyed = kernel.destroy();
    await vi.waitFor(() => expect(worker.lastMessage("destroy")).toBeDefined());
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await destroyed;
    expect(worker.terminated).toBe(true);
    expect(audio.node.port.postMessage.mock.calls.filter(([message]) => message.type === "detach")).toHaveLength(1);
    expect(diagnostics.some(message => message.includes("PCM audio context is quarantined"))).toBe(true);
    const successor = new BrowserComputer({
      onHostDiagnostic: event => diagnostics.push(event.message) });
    const replacement = successor.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(2));
    const replacementWorker = MockWorker.instances[1]!;
    replacementWorker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    replacementWorker.simulateMessage({ type: "audio_activity" });
    await replacement;
    await vi.waitFor(() => expect(internals(successor).getAudioState()).toBe("unavailable"));
    await expect(successor.resumeAudio()).rejects.toThrow("context is quarantined");
    expect(audio.AudioWorkletNodeCtor).toHaveBeenCalledOnce();
    completeResume();
    expect((await resume).message).toBe("PCM output is closed");
    await expect(successor.resumeAudio()).rejects.toThrow("context is quarantined");
    const replacementDestroyed = successor.destroy();
    await vi.waitFor(() => expect(replacementWorker.lastMessage("destroy")).toBeDefined());
    replacementWorker.simulateMessage({ type: "response", requestId: replacementWorker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await replacementDestroyed;
  });

  it("keeps kernel and storage handoff independent of unconfirmed audio mirror retirement", async () => {
    const audio = browserAudioGlobals();
    audio.node.port.postMessage.mockImplementation(() => {});
    const BrowserComputer = await loadBrowserComputer();
    const diagnostics: string[] = [];
    const kernel = new BrowserComputer({
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message) });
    const initializing = kernel.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await new Promise(resolve => setTimeout(resolve, 0));
    const worker = MockWorker.instances[0]!;
    worker.simulateMessage({ type: "ready", pcmPort: { close: vi.fn() } });
    worker.simulateMessage({ type: "audio_activity" });
    await initializing;
    await vi.waitFor(() => expect(internals(kernel).getAudioState()).toBe("suspended"));
    const held = stubPersistenceWebLocks();
    const request = navigator.locks.request as unknown as (
      name: string, options: unknown, operation: (lock: object | null) => Promise<unknown>,
    ) => Promise<unknown>;
    let releaseAcquisition!: () => void;
    let enteredAcquisition!: () => void;
    const acquisitionPaused = new Promise<void>(resolve => { enteredAcquisition = resolve; });
    const acquisitionResumed = new Promise<void>(resolve => { releaseAcquisition = resolve; });
    vi.stubGlobal("navigator", { locks: {
      request: (name: string, options: unknown, operation: (lock: object | null) => Promise<unknown>) =>
        request(name, options, async lock => {
          if (name.startsWith("kandelo-rootfs-journal:")) {
            enteredAcquisition();
            await acquisitionResumed;
          }
          return operation(lock);
        }),
    } });
    const waitingSuccessor = new BrowserComputer();
    const pendingBoot = waitingSuccessor.start({
      from: { file: {} as FileSystemFileHandle },
      kernel: new ArrayBuffer(8),
      savedComputer: { name: "audio-retirement-race" },
    });
    await acquisitionPaused;
    let releaseModule!: () => void;
    const moduleReady = new Promise<void>(resolve => { releaseModule = resolve; });
    audio.addModule.mockImplementationOnce(() => moduleReady);
    const { BrowserPcmDriver } = await import("../src/audio/browser-pcm-driver");
    const waitingDriver = new BrowserPcmDriver({ workletUrl: "/pending-worklet.js" });
    const pendingPrepare = expect(waitingDriver.prepareRemote({ close: vi.fn() } as unknown as MessagePort))
      .rejects.toThrow("transport retirement is unconfirmed");
    const destruction = kernel.destroy();
    await new Promise(resolve => setTimeout(resolve, 0));
    worker.simulateMessage({ type: "response", requestId: worker.lastMessage("destroy").requestId,
      result: { gracefulDetachComplete: true } });
    await destruction;
    expect(worker.terminated).toBe(true);
    expect(kernel.getPersistenceShutdownFailure()).toBeNull();
    expect(internals(kernel).hasUnconfirmedKernelQuiescence()).toBe(false);
    expect(diagnostics.some(message => message.includes("PCM output shutdown failed"))).toBe(true);
    releaseAcquisition();
    releaseModule();
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(2));
    MockWorker.instances[1]!.simulateMessage({ type: "ready" });
    await pendingBoot;
    await pendingPrepare;
    expect(audio.AudioWorkletNodeCtor).toHaveBeenCalledOnce();
    audio.node.port.onmessage?.({ data: { type: "detached" } } as MessageEvent);
    const successor = new BrowserComputer();
    const successorBoot = successor.start({ from: new Uint8Array(0), kernel: new ArrayBuffer(8) });
    await vi.waitFor(() => expect(MockWorker.instances).toHaveLength(3));
    MockWorker.instances[2]!.simulateMessage({ type: "ready" });
    await successorBoot;
    for (const [computer, realm] of [[waitingSuccessor, MockWorker.instances[1]!], [successor, MockWorker.instances[2]!]] as const) {
      const closed = computer.destroy();
      await vi.waitFor(() => expect(realm.lastMessage("destroy")).toBeDefined());
      realm.simulateMessage({ type: "response", requestId: realm.lastMessage("destroy").requestId,
        result: { gracefulDetachComplete: true } });
      await closed;
    }
    expect(held.size).toBe(0);
  });
});
