/**
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
 * Adding retirement checks to programs (host/src/program/retirement-checks.ts): the
 * kernel's own rewriter module, how a process Worker compiles guest code
 * with it, the rewriter Worker's service, and what a program does when
 * checks cannot be added. crates/retirement-checks tests the rewriting; the
 * browser spec killed-busy-worker.spec.ts tests killing real programs.
 */
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import {
  CH_REGION_SIZE,
  CH_TOTAL_SIZE,
  RETIREMENT_IMPORT_CHANNEL,
  RETIREMENT_IMPORT_MODULE,
  RETIREMENT_WORD_OFFSET,
} from "../src/generated/abi";
import {
  RetirementChecksRewriter,
  addsRetirementChecks,
  compileGuestModule,
  retirementChecksMaxPages,
  resumeCodeChecks,
  retirementImports,
  useRetirementChecks,
} from "../src/program/retirement-checks";
import {
  RetirementChecksService,
  type RetirementChecksReply,
  type RetirementChecksWorker,
} from "../src/kernel/retirement-checks-service";
import { prepareChannel } from "../src/program/process-memory-views";
import { WasmModuleCache } from "../src/kernel/wasm-module-cache";
import { wasmModuleImports } from "../src/program/wasm-module-reflection";
import { kernelRetirementChecksModule } from "./support/syscall-submit-module";

const HEADER = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
const TYPES = [0x01, 0x04, 0x01, 0x60, 0x00, 0x00];
const text = (value: string) => [value.length, ...new TextEncoder().encode(value)];
const section = (id: number, body: number[]) => [id, body.length, ...body];
/** One function, exported as `spin`, that loops forever. */
const SPIN = [
  ...section(3, [1, 0]),
  ...section(7, [1, ...text("spin"), 0, 0]),
  ...section(10, [1, 7, 0, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b]),
];
const MEMORY_IMPORT = [...text("env"), ...text("memory"), 2, 3, 1, 16];
const CHANNEL_IMPORT = [...text("env"), ...text("__channel_base"), 3, 0x7f, 1];
const PROGRAM = new Uint8Array([
  ...HEADER, ...TYPES, ...section(2, [2, ...MEMORY_IMPORT, ...CHANNEL_IMPORT]), ...SPIN,
]);
/** Imports nothing, not even the memory. */
const LIBRARY = new Uint8Array([...HEADER, ...TYPES, ...SPIN]);
const MALFORMED = new Uint8Array([...HEADER, 0x01, 0x7f, 0x00]);
const CHANNEL = 2 * 65536;

let rewriter: WebAssembly.Module;
beforeAll(async () => { rewriter = await kernelRetirementChecksModule(); });
afterEach(() => {
  useRetirementChecks(undefined, 0, 4, new WebAssembly.Memory({ initial: 1 }));
  vi.restoreAllMocks();
});

function processMemory(retired: boolean): WebAssembly.Memory {
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 16, shared: true });
  prepareChannel(memory, CHANNEL);
  if (retired) new DataView(memory.buffer).setBigUint64(CHANNEL + RETIREMENT_WORD_OFFSET, 0n, true);
  return memory;
}

/** Run `spin` for a retired thread: it returns only because of the check. */
function spinRetired(module: WebAssembly.Module): void {
  const memory = processMemory(true);
  useRetirementChecks(rewriter, CHANNEL, 4, memory);
  const instance = new WebAssembly.Instance(module, {
    env: { memory, __channel_base: new WebAssembly.Global({ value: "i32", mutable: true }, CHANNEL) },
    ...retirementImports(),
  });
  expect(() => (instance.exports.spin as () => void)()).toThrow(/unreachable/i);
}

describe("retirement checks", () => {
  it("prepares a channel with its address after it", () => {
    expect(RETIREMENT_WORD_OFFSET).toBe(CH_TOTAL_SIZE);
    expect(CH_REGION_SIZE).toBe(CH_TOTAL_SIZE + 8);
    const memory = new WebAssembly.Memory({ initial: 4, maximum: 16, shared: true });
    new Uint8Array(memory.buffer).fill(0xff);
    prepareChannel(memory, CHANNEL);
    const view = new DataView(memory.buffer, CHANNEL);
    expect(view.getBigUint64(RETIREMENT_WORD_OFFSET, true)).toBe(BigInt(CHANNEL));
    expect(view.getUint32(0, true)).toBe(0);
    expect(view.getUint8(CH_REGION_SIZE)).toBe(0xff);
  });

  it("makes a program leave a loop, through its own channel global", () => {
    const result = new RetirementChecksRewriter(rewriter).rewrite(PROGRAM, "channel-global");
    expect(result.bytes).toBeDefined();
    spinRetired(new WebAssembly.Module(result.bytes!));
  });

  it("reads a program from shared memory and reuses its instance", () => {
    const shared = new Uint8Array(new SharedArrayBuffer(PROGRAM.byteLength));
    shared.set(PROGRAM);
    const checks = new RetirementChecksRewriter(rewriter);
    const first = checks.rewrite(shared, "channel-global").bytes!;
    expect(checks.rewrite(shared, "channel-global").bytes).toEqual(first);
    expect(shared).toEqual(PROGRAM);
  });

  it("says when a module does not import its channel's address", () => {
    expect(new RetirementChecksRewriter(rewriter).rewrite(LIBRARY, "channel-global"))
      .toEqual({ needsChannelAddress: true });
  });

  it("compiles a module without a memory for this thread's channel", () => {
    useRetirementChecks(rewriter, CHANNEL, 4, processMemory(false));
    expect(addsRetirementChecks()).toBe(true);
    spinRetired(compileGuestModule(LIBRARY, "a library"));
  });

  // Every fork-instrumented library has globals of its own.
  it.each([["", LIBRARY], [" with a global", new Uint8Array([
    ...HEADER, ...TYPES, ...section(3, [1, 0]), ...section(6, [1, 0x7f, 1, 0x41, 0, 0x0b]),
    ...section(7, [1, ...text("spin"), 0, 0]),
    ...section(10, [1, 11, 0, 0x41, 0, 0x24, 0, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b]),
  ])]])("compiles a module%s that other Workers run for the channel of each", (_name, library) => {
    useRetirementChecks(rewriter, 65536, 4, processMemory(false));
    const module = compileGuestModule(library, "a library", true);
    expect(WebAssembly.Module.imports(module)).toContainEqual(
      { module: RETIREMENT_IMPORT_MODULE, name: RETIREMENT_IMPORT_CHANNEL, kind: "global" });
    spinRetired(module);
  });

  it("only counts in a program of a memory group, which has no channel word", () => {
    const memory = processMemory(false);
    useRetirementChecks(rewriter, CHANNEL, 4, memory, true);
    expect(retirementImports()).toEqual({});
    expect(resumeCodeChecks()).toBe("grouped");
    // Neither the module of its own Worker nor one for others gets an import.
    for (const shared of [false, true]) {
      const module = compileGuestModule(PROGRAM, "a program", shared);
      expect(WebAssembly.Module.imports(module)).toEqual(WebAssembly.Module.imports(new WebAssembly.Module(PROGRAM)));
    }
    expect(new RetirementChecksRewriter(rewriter).rewrite(PROGRAM, "grouped").bytes!.byteLength)
      .toBeGreaterThan(PROGRAM.byteLength);
  });

  it("compiles modules unchanged where the engine needs no checks", () => {
    expect(addsRetirementChecks()).toBe(false);
    expect(retirementImports()).toEqual({});
    expect(WebAssembly.Module.imports(compileGuestModule(LIBRARY, "a library"))).toEqual([]);
  });

  it("lets the engine refuse a malformed module", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    useRetirementChecks(rewriter, CHANNEL, 4, processMemory(false));
    expect(() => compileGuestModule(MALFORMED, "a library")).toThrow(WebAssembly.CompileError);
    expect(warn).not.toHaveBeenCalled();
    // The rewriter still works afterwards.
    spinRetired(compileGuestModule(LIBRARY, "a library"));
  });

  it("declares a small memory for a small module", () => {
    expect(retirementChecksMaxPages(100_000)).toBeLessThan(160);
    expect(retirementChecksMaxPages(100_000_000)).toBe(1024);
  });
});

/** A rewriter Worker that answers in this realm, on a later turn. */
class LocalWorker implements RetirementChecksWorker {
  rewriter: RetirementChecksRewriter | undefined;
  received: (reply: RetirementChecksReply) => void = () => {};
  fail: (reason: string) => void = () => {};
  terminated = false;
  silent = false;
  postMessage(message: Parameters<RetirementChecksWorker["postMessage"]>[0]): void {
    if (message.type === "init") {
      this.rewriter = new RetirementChecksRewriter(message.rewriter);
      return;
    }
    if (this.silent) return;
    setTimeout(() => {
      try {
        const result = this.rewriter!.rewrite(new Uint8Array(message.program), message.base);
        this.received(result.bytes
          ? { id: message.id, bytes: result.bytes.buffer, skippedFunctions: 0 } : { id: message.id });
      } catch (error) {
        this.received({ id: message.id, error: (error as Error).message });
      }
    });
  }
  onMessage(received: LocalWorker["received"]): void { this.received = received; }
  onFailure(failed: LocalWorker["fail"]): void { this.fail = failed; }
  terminate(): void { this.terminated = true; }
}

describe("the rewriter Worker", () => {
  function service() {
    const workers: LocalWorker[] = [];
    const create = () => { const worker = new LocalWorker(); workers.push(worker); return worker; };
    return { service: new RetirementChecksService(create, rewriter), workers };
  }

  it("starts with the kernel and rewrites what the module cache compiles", async () => {
    const { service: checks, workers } = service();
    expect(workers).toHaveLength(1);
    const cache = new WasmModuleCache({ rewrite: (image) => checks.rewrite(image) });
    const bytes = PROGRAM.slice().buffer;
    const module = await cache.programModule(bytes);
    spinRetired(module);
    // Everything else about the program keeps to its own bytes.
    expect(new Uint8Array(bytes)).toEqual(PROGRAM);
    expect(wasmModuleImports(module).map(({ name }) => name)).toEqual(["memory", "__channel_base"]);
    expect(cache.stats().compiles).toBe(1);
  });

  it("rewrites a shared library for the channel of whoever runs it", async () => {
    const { service: checks } = service();
    spinRetired(await WebAssembly.compile((await checks.rewrite(LIBRARY.slice().buffer, { wide: false }))!));
  });

  it("answers concurrent requests each with its own program", async () => {
    const { service: checks } = service();
    const [program, library] = await Promise.all([
      checks.rewrite(PROGRAM.slice().buffer), checks.rewrite(LIBRARY.slice().buffer),
    ]);
    expect(program!.byteLength).toBeGreaterThan(PROGRAM.byteLength);
    expect(library).toBeUndefined();
  });

  it("launches a program without checks, and says so, when its Worker fails", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { service: checks, workers } = service();
    workers[0]!.silent = true;
    const cache = new WasmModuleCache({ rewrite: (image) => checks.rewrite(image) });
    const launch = cache.programModule(PROGRAM.slice().buffer);
    await vi.waitFor(() => expect(cache.stats().compiles).toBe(1));
    workers[0]!.fail("out of memory");
    expect(await launch).toBeInstanceOf(WebAssembly.Module);
    expect(workers[0]!.terminated).toBe(true);
    expect(warn.mock.calls).toEqual([[expect.stringMatching(/runs without retirement checks.*out of memory/)]]);
    // The next launch gets a new Worker.
    expect(await checks.rewrite(PROGRAM.slice().buffer)).toBeDefined();
    expect(workers).toHaveLength(2);
  });

  it("releases waiting launches when the kernel ends, and starts nothing after", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { service: checks, workers } = service();
    workers[0]!.silent = true;
    const waiting = checks.rewrite(PROGRAM.slice().buffer);
    checks.terminate();
    expect(await waiting).toBeUndefined();
    expect(await checks.rewrite(PROGRAM.slice().buffer)).toBeUndefined();
    expect(workers).toHaveLength(1);
    expect(warn).not.toHaveBeenCalled();
  });
});
