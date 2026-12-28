import { plainProgramFacts } from "./support/program-facts";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { afterEach, describe, expect, it, vi } from "vitest";

import { WasmModuleCache } from "../src/wasm-module-cache";
import { wasmModuleImports } from "../src/wasm-module-reflection";
import { importsStatCache } from "../src/stat-lease";

/** An empty module plus one custom section, so `tag` changes the bytes. */
function moduleBytes(tag: string, padding = 0): ArrayBuffer {
  const name = new TextEncoder().encode(tag);
  const payload = new Uint8Array(1 + name.length + padding);
  payload[0] = name.length;
  payload.set(name, 1);
  // Section payloads stay under 128 bytes so the size is a one-byte LEB128.
  expect(payload.length).toBeLessThan(128);
  const bytes = new Uint8Array(8 + 2 + payload.length);
  bytes.set([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, payload.length]);
  bytes.set(payload, 10);
  return bytes.buffer;
}

function copy(bytes: ArrayBuffer): ArrayBuffer {
  return bytes.slice(0);
}

const noRetention = { maxBytes: 0, idleMs: 0 };

/**
 * A kernel file version, as each exec of one unchanged file presents it.
 * Separate calls name separate files.
 */
let lastFileVersion = 0n;
async function fileVersion(): Promise<{ kernel: WebAssembly.Instance; version: bigint }> {
  const kernel = new WebAssembly.Instance(await WebAssembly.compile(moduleBytes("kernel")));
  return { kernel, version: ++lastFileVersion };
}

function forceGc(): () => void {
  setFlagsFromString("--expose-gc");
  return runInNewContext("gc") as () => void;
}

describe("WasmModuleCache", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("reuses the admitted buffer and compiles independent buffers separately", async () => {
    const compile = vi.fn((bytes: ArrayBuffer) => WebAssembly.compile(bytes));
    const cache = new WasmModuleCache({ compile });
    const bytes = moduleBytes("a");

    const first = await cache.programModule(bytes);
    const second = await cache.programModule(bytes);
    const third = await cache.programModule(copy(bytes));

    expect(second).toBe(first);
    expect(third).not.toBe(first);
    expect(compile).toHaveBeenCalledTimes(2);
    expect(cache.stats()).toMatchObject({ compiles: 2, hits: 1, digests: 0 });
  });

  it("never reuses a module for different bytes", async () => {
    const cache = new WasmModuleCache();
    const a = await cache.programModule(moduleBytes("a"));
    const b = await cache.programModule(moduleBytes("b"));
    // Independent buffers can have equal length and different contents.
    expect(moduleBytes("a").byteLength).toBe(moduleBytes("b").byteLength);
    expect(b).not.toBe(a);
    expect(cache.stats().compiles).toBe(2);
  });

  it("keys ordinary files by their kernel and file version", async () => {
    const cache = new WasmModuleCache();
    const kernelModule = await WebAssembly.compile(moduleBytes("kernel"));
    const kernel = new WebAssembly.Instance(kernelModule);
    const version = { kernel, version: 1n };
    const bytes = moduleBytes("a");
    const reopened = copy(bytes);
    const [first, second] = await Promise.all([
      cache.programModule(bytes, version),
      cache.programModule(reopened, version),
    ]);
    expect(second).toBe(first);
    expect(cache.programTemplateId(reopened)).toEqual(cache.programTemplateId(bytes));
    expect(cache.stats().digests).toBe(0);

    const rewritten = await cache.programModule(moduleBytes("b"), { kernel, version: 2n });
    expect(rewritten).not.toBe(first);
    const otherKernel = new WebAssembly.Instance(kernelModule);
    const otherBuffer = copy(bytes);
    const otherFile = await cache.programModule(otherBuffer, { kernel: otherKernel, version: 1n });
    expect(otherFile).not.toBe(first);
    expect(cache.programTemplateId(otherBuffer)).not.toEqual(cache.programTemplateId(bytes));
    expect(cache.stats()).toMatchObject({ compiles: 3, digests: 0 });
  });

  it("uses a verified archive key for compilation and fork setup without hashing the Wasm", async () => {
    const cache = new WasmModuleCache();
    const bytes = moduleBytes("a");
    const reopened = copy(bytes);
    const archiveKey = new Uint8Array(32).fill(1);
    const module = await cache.programModule(bytes, { archiveKey });
    expect(await cache.programModule(reopened, { archiveKey: archiveKey.slice() })).toBe(module);
    expect(cache.programTemplateId(reopened)).toEqual(archiveKey);
    expect(await cache.programModule(moduleBytes("b"), { archiveKey: new Uint8Array(32).fill(2) }))
      .not.toBe(module);
    expect(cache.stats()).toMatchObject({ digests: 0, compiles: 2, hits: 1 });
  });

  it("keeps the template ID a frozen machine gave a program", async () => {
    const cache = new WasmModuleCache();
    const bytes = moduleBytes("a");
    const frozenTemplateId = new Uint8Array(32).fill(3);
    const module = await cache.programModule(bytes, { frozenTemplateId });
    expect(cache.programTemplateId(bytes)).toEqual(frozenTemplateId);
    expect(await cache.programModule(copy(bytes), { frozenTemplateId: frozenTemplateId.slice() })).toBe(module);
    expect(await cache.programModule(moduleBytes("b"), { frozenTemplateId: new Uint8Array(32).fill(4) }))
      .not.toBe(module);
  });

  it("gives no later program the template ID of a frozen one", async () => {
    const frozenHost = new WasmModuleCache();
    await frozenHost.programModule(moduleBytes("a"));
    const frozen = moduleBytes("b");
    await frozenHost.programModule(frozen);
    const frozenTemplateId = frozenHost.programTemplateId(frozen)!;

    const cache = new WasmModuleCache();
    await cache.programModule(copy(frozen), { frozenTemplateId });
    const first = moduleBytes("c");
    const second = moduleBytes("d");
    await cache.programModule(first);
    await cache.programModule(second);
    expect(first.byteLength).toBe(frozen.byteLength);
    expect(cache.programTemplateId(first)).not.toEqual(frozenTemplateId);
    expect(cache.programTemplateId(second)).not.toEqual(frozenTemplateId);
  });

  it("returns a copy of the fork template ID for the exact identified buffer", async () => {
    const cache = new WasmModuleCache();
    const bytes = moduleBytes("original");
    expect(cache.programTemplateId(bytes)).toBeUndefined();

    await cache.programModule(bytes);

    expect(cache.programTemplateId(copy(bytes))).toBeUndefined();
    const id = cache.programTemplateId(bytes)!;
    expect(id).toHaveLength(32);
    cache.programTemplateId(bytes)!.fill(0);
    expect(cache.programTemplateId(bytes)).toEqual(id);
  });

  it("joins concurrent requests for the same admitted buffer to one compilation", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const compile = vi.fn(async (bytes: ArrayBuffer) => {
      await gate;
      return WebAssembly.compile(bytes);
    });
    const cache = new WasmModuleCache({ compile });
    const bytes = moduleBytes("a");

    const requests = [
      cache.programModule(bytes),
      cache.programModule(bytes),
      cache.programModule(bytes),
    ];
    await vi.waitFor(() => expect(compile).toHaveBeenCalledTimes(1));
    release();
    const [first, second, third] = await Promise.all(requests);

    expect(second).toBe(first);
    expect(third).toBe(first);
    expect(compile).toHaveBeenCalledTimes(1);
    expect(cache.stats()).toMatchObject({ compiles: 1, joins: 2 });
  });

  it("reports compile failures to every caller and never caches them", async () => {
    const cache = new WasmModuleCache();
    const invalid = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x7f])
      .buffer;

    await expect(Promise.all([
      cache.programModule(invalid),
      cache.programModule(invalid),
    ])).rejects.toBeInstanceOf(WebAssembly.CompileError);
    await expect(cache.programModule(invalid))
      .rejects.toBeInstanceOf(WebAssembly.CompileError);

    expect(cache.stats()).toMatchObject({
      compiles: 2,
      compileFailures: 2,
      joins: 1,
      liveEntries: 0,
    });
  });

  it("keys thread modules on the original program identity and patches once", async () => {
    const compile = vi.fn((bytes: ArrayBuffer) => WebAssembly.compile(bytes));
    const cache = new WasmModuleCache({ compile });
    const program = moduleBytes("program");
    const patch = vi.fn(() => moduleBytes("thread"));
    const proof = { archiveKey: new Uint8Array(32).fill(1) };

    const programModule = await cache.programModule(program, proof);
    const thread = await cache.threadModule(program, patch);
    const sameProgramOtherProcess = copy(program);
    await cache.programModule(sameProgramOtherProcess, proof);
    const otherThread = await cache.threadModule(sameProgramOtherProcess, patch);

    expect(thread).not.toBe(programModule);
    expect(otherThread).toBe(thread);
    expect(patch).toHaveBeenCalledTimes(1);
    expect(compile).toHaveBeenCalledTimes(2);
    expect(cache.stats()).toMatchObject({
      digests: 0,
      threadCompiles: 1,
      threadHits: 1,
      threadJoins: 0,
    });
  });

  it("uses the program module when the thread patch leaves the bytes unchanged", async () => {
    const compile = vi.fn((bytes: ArrayBuffer) => WebAssembly.compile(bytes));
    const cache = new WasmModuleCache({ compile });
    const program = moduleBytes("no-start-section");

    const programModule = await cache.programModule(program);
    const thread = await cache.threadModule(program, (bytes) => bytes);

    expect(thread).toBe(programModule);
    expect(compile).toHaveBeenCalledTimes(1);
    expect(cache.stats()).toMatchObject({ threadCompiles: 0, hits: 1 });
  });

  it("gives back the private copies it compiles from, and only those", async () => {
    const compiled: ArrayBuffer[] = [];
    const cache = new WasmModuleCache({
      compile: (bytes) => { compiled.push(bytes); return WebAssembly.compile(bytes); },
    });
    const image = cache.sharedProgramImage(moduleBytes("program"));
    let patchSource!: ArrayBuffer;

    await cache.programModule(image);
    await cache.threadModule(image, (source) => {
      patchSource = source;
      return moduleBytes("thread");
    });

    expect(compiled).toHaveLength(2);
    expect([...compiled, patchSource].map((bytes) => bytes.detached)).toEqual([true, true, true]);

    // The caller still owns a private buffer it passed in, and a failed
    // compilation gives back its copy too.
    const own = moduleBytes("own");
    await cache.programModule(own);
    expect(own.detached).toBe(false);
    const invalid = new SharedArrayBuffer(8);
    await expect(cache.programModule(invalid)).rejects.toBeInstanceOf(WebAssembly.CompileError);
    expect(compiled.at(-1)!.detached).toBe(true);
  });

  it("bounds retention by bytes, keeps the most recently launched, and skips oversized modules", async () => {
    const small = moduleBytes("s");
    const cache = new WasmModuleCache({
      retention: { maxBytes: small.byteLength * 2, idleMs: 60_000 },
    });

    await cache.programModule(moduleBytes("a"));
    await cache.programModule(moduleBytes("b"));
    expect(cache.stats()).toMatchObject({ retainedEntries: 2 });
    // A third launch evicts the least recently launched one.
    await cache.programModule(moduleBytes("c"));
    expect(cache.stats()).toMatchObject({
      retainedEntries: 2,
      retainedBytes: small.byteLength * 2,
    });
    // A module larger than the whole bound is never retained.
    await cache.programModule(moduleBytes("big", 40));
    expect(cache.stats()).toMatchObject({ retainedEntries: 2 });
  });

  it("retains large modules in their own pool without evicting small ones", async () => {
    const small = moduleBytes("s");
    const large = moduleBytes("L", 40);
    const cache = new WasmModuleCache({
      retention: {
        maxBytes: small.byteLength * 2,
        largeMaxBytes: large.byteLength * 2,
        idleMs: 60_000,
      },
    });
    // A large module joins its pool at its second launch of the same file.
    const twice = async (bytes: ArrayBuffer) => {
      const file = await fileVersion();
      await cache.programModule(copy(bytes), file);
      await cache.programModule(copy(bytes), file);
    };

    await cache.programModule(moduleBytes("a"));
    await cache.programModule(moduleBytes("b"));
    await twice(moduleBytes("L1", 39));
    await twice(moduleBytes("L2", 39));
    expect(cache.stats()).toMatchObject({
      retainedEntries: 4,
      retainedBytes: small.byteLength * 2 + large.byteLength * 2,
      retainedLargeBytes: large.byteLength * 2,
    });
    // A third large module evicts the oldest large one, never a small one.
    await twice(moduleBytes("L3", 39));
    expect(cache.stats()).toMatchObject({
      retainedEntries: 4,
      retainedLargeBytes: large.byteLength * 2,
    });
    // A third small module evicts the oldest small one, never a large one.
    await cache.programModule(moduleBytes("c"));
    expect(cache.stats()).toMatchObject({
      retainedEntries: 4,
      retainedLargeBytes: large.byteLength * 2,
    });
    // A module larger than the large pool is never retained.
    await twice(moduleBytes("huge", 100));
    expect(cache.stats()).toMatchObject({ retainedEntries: 4 });
  });

  it("holds a large module only once it is launched again within the window", async () => {
    vi.useFakeTimers();
    const cache = new WasmModuleCache({
      retention: { maxBytes: 8, largeMaxBytes: 1 << 20, idleMs: 30_000 },
      now: () => Date.now(),
    });
    const bytes = moduleBytes("L", 40);
    const file = await fileVersion();
    await cache.programModule(copy(bytes), file);
    expect(cache.stats().retainedEntries).toBe(0);
    // A launch after the window closed is again a first use.
    await vi.advanceTimersByTimeAsync(30_001);
    await cache.programModule(copy(bytes), file);
    expect(cache.stats().retainedEntries).toBe(0);
    await vi.advanceTimersByTimeAsync(29_000);
    await cache.programModule(copy(bytes), file);
    expect(cache.stats()).toMatchObject({
      retainedEntries: 1,
      retainedLargeBytes: bytes.byteLength,
    });
    await vi.advanceTimersByTimeAsync(30_001);
    expect(cache.stats()).toMatchObject({
      retainedEntries: 0,
      retainedBytes: 0,
      retainedLargeBytes: 0,
    });
  });

  it("restarts the window when the host releases a module", async () => {
    vi.useFakeTimers();
    const compile = vi.fn((bytes: ArrayBuffer) => WebAssembly.compile(bytes));
    const cache = new WasmModuleCache({
      compile,
      retention: { maxBytes: 8, largeMaxBytes: 1 << 20, idleMs: 30_000 },
      now: () => Date.now(),
    });
    const bytes = moduleBytes("L", 40);
    const file = await fileVersion();
    // The first run outlives the window; its end still counts as a use.
    const module = await cache.programModule(copy(bytes), file);
    await vi.advanceTimersByTimeAsync(45_000);
    cache.released(module);
    await vi.advanceTimersByTimeAsync(20_000);
    // The second launch within the window of that end joins the pool.
    expect(await cache.programModule(copy(bytes), file)).toBe(module);
    expect(cache.stats().retainedEntries).toBe(1);
    // The second run also outlives the window; its end renews it.
    await vi.advanceTimersByTimeAsync(45_000);
    cache.released(module);
    await vi.advanceTimersByTimeAsync(29_000);
    expect(cache.stats().retainedEntries).toBe(1);
    expect(compile).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1_001);
    expect(cache.stats().retainedEntries).toBe(0);
    // A module the cache did not produce is ignored.
    cache.released(await WebAssembly.compile(moduleBytes("x")));
    expect(cache.stats().retainedEntries).toBe(0);
  });

  it("releases retained modules once their idle window passes", async () => {
    vi.useFakeTimers();
    const cache = new WasmModuleCache({
      retention: { maxBytes: 1 << 20, idleMs: 30_000 },
      now: () => Date.now(),
    });
    await cache.programModule(moduleBytes("a"));
    await vi.advanceTimersByTimeAsync(20_000);
    await cache.programModule(moduleBytes("b"));
    expect(cache.stats().retainedEntries).toBe(2);

    await vi.advanceTimersByTimeAsync(10_001);
    expect(cache.stats().retainedEntries).toBe(1);
    // A launch renews the window for that module only.
    await cache.programModule(moduleBytes("b"));
    await vi.advanceTimersByTimeAsync(29_000);
    expect(cache.stats().retainedEntries).toBe(1);
    await vi.advanceTimersByTimeAsync(1_001);
    expect(cache.stats()).toMatchObject({ retainedEntries: 0, retainedBytes: 0 });
  });

  it("holds no module alive once its last user drops it", async () => {
    const gc = forceGc();
    // A plain counter: a vi.fn() would itself retain every returned module.
    let compiles = 0;
    const cache = new WasmModuleCache({
      compile: (bytes) => {
        compiles += 1;
        return WebAssembly.compile(bytes);
      },
      retention: noRetention,
    });
    const bytes = moduleBytes("a");

    let user: WebAssembly.Module | null = await cache.programModule(bytes);
    await new Promise((resolve) => setTimeout(resolve, 0));
    gc();
    // A live user keeps the entry shareable.
    expect(await cache.programModule(bytes)).toBe(user);
    expect(compiles).toBe(1);

    user = null;
    await new Promise((resolve) => setTimeout(resolve, 0));
    gc();
    expect(cache.stats().liveEntries).toBe(0);
    await cache.programModule(bytes);
    expect(compiles).toBe(2);
  });

  it("shares one image per identified program across launches", async () => {
    const cache = new WasmModuleCache();
    const proof = { archiveKey: new Uint8Array(32).fill(7) };
    const bytes = moduleBytes("shared");
    const reopened = copy(bytes);
    await cache.programModule(bytes, proof);
    await cache.programModule(reopened, proof);

    const image = cache.sharedProgramImage(bytes);
    expect(image).toBeInstanceOf(SharedArrayBuffer);
    expect(new Uint8Array(image)).toEqual(new Uint8Array(bytes));
    // A later launch of the same content gets the same image, not a copy.
    expect(cache.sharedProgramImage(reopened)).toBe(image);
    // The image keeps its identity for fork and thread setup.
    expect(cache.programTemplateId(image)).toEqual(cache.programTemplateId(bytes));
    expect(cache.cachedModuleForOwnedBytes(image, "program"))
      .toBe(await cache.programModule(bytes, proof));
    const thread = await cache.threadModule(image, (source) => {
      expect(source).toBeInstanceOf(ArrayBuffer);
      return moduleBytes("shared-thread");
    });
    expect(thread).toBeInstanceOf(WebAssembly.Module);

    // Different content never shares an image.
    const other = moduleBytes("other");
    await cache.programModule(other, { archiveKey: new Uint8Array(32).fill(8) });
    expect(cache.sharedProgramImage(other)).not.toBe(image);
  });

  it("finds the shared image of content the kernel identified, without its bytes", async () => {
    const cache = new WasmModuleCache();
    const kernel = {} as WebAssembly.Instance;
    const bytes = moduleBytes("known"), size = bytes.byteLength;
    expect(cache.sharedImageOf({ kernel, version: 5n }, size)).toBeUndefined();
    await cache.programModule(bytes, { kernel, version: 5n });
    const image = cache.sharedProgramImage(bytes);
    expect(cache.sharedImageOf({ kernel, version: 5n }, size)).toBe(image);
    expect(cache.sharedProgramImage(image)).toBe(image);
    // Another version, another kernel and another length are other programs.
    expect(cache.sharedImageOf({ kernel, version: 6n }, size)).toBeUndefined();
    expect(cache.sharedImageOf({ kernel: {} as WebAssembly.Instance, version: 5n }, size)).toBeUndefined();
    expect(cache.sharedImageOf({ kernel, version: 5n }, size + 1)).toBeUndefined();

    const archived = moduleBytes("archived"), archiveKey = new Uint8Array(32).fill(3);
    await cache.programModule(archived, { archiveKey });
    const archivedImage = cache.sharedProgramImage(archived);
    expect(cache.sharedImageOf({ archiveKey }, archived.byteLength)).toBe(archivedImage);
  });

  it("drops a shared image once no holder keeps it", async () => {
    const gc = forceGc();
    const cache = new WasmModuleCache({ retention: noRetention });
    const proof = { archiveKey: new Uint8Array(32).fill(9) };
    const bytes = moduleBytes("transient");
    await cache.programModule(bytes, proof);
    let image: SharedArrayBuffer | null = cache.sharedProgramImage(bytes);
    const first = new WeakRef(image);
    image = null;
    await new Promise((resolve) => setTimeout(resolve, 0));
    gc();
    expect(first.deref()).toBeUndefined();
    const next = cache.sharedProgramImage(bytes);
    expect(new Uint8Array(next)).toEqual(new Uint8Array(bytes));
  });

  it("clear() drops every entry and retained module", async () => {
    const compile = vi.fn((bytes: ArrayBuffer) => WebAssembly.compile(bytes));
    const cache = new WasmModuleCache({ compile });
    const bytes = moduleBytes("a");
    const before = await cache.programModule(bytes);
    cache.clear();
    expect(cache.stats()).toMatchObject({ liveEntries: 0, retainedEntries: 0 });
    const after = await cache.programModule(bytes);
    expect(after).not.toBe(before);
    expect(compile).toHaveBeenCalledTimes(2);
  });
});

describe("program reflection in the kernel's realm", () => {
  // (module (type (func)) (import "env" "callback" (func (type 0))))
  const importingModule = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
    0x02, 0x10, 0x01,
    0x03, 0x65, 0x6e, 0x76,
    0x08, 0x63, 0x61, 0x6c, 0x6c, 0x62, 0x61, 0x63, 0x6b,
    0x00, 0x00,
  ]).buffer;

  it("keeps a compiled program's imports readable when the engine cannot reflect them", async () => {
    // Safari's JavaScriptCore throws from WebAssembly.Module.imports() for
    // fork artifacts with tag and GC reference imports. Kernel-side policy
    // must have the imports from the reader of the bytes the cache compiled.
    const read = vi.fn(() => plainProgramFacts(new WebAssembly.Module(importingModule)));
    const module = await new WasmModuleCache({ read }).programModule(importingModule.slice(0));
    expect(read).toHaveBeenCalledOnce();
    const imports = vi.spyOn(WebAssembly.Module, "imports").mockImplementation(() => {
      throw new TypeError("WebAssembly.Module.imports unable to produce import descriptors for the given module");
    });
    try {
      expect(wasmModuleImports(module)).toEqual([{ module: "env", name: "callback", kind: "function" }]);
      expect(importsStatCache(module)).toBe(false);
    } finally {
      imports.mockRestore();
    }
  });
});
