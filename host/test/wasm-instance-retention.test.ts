import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { runInNewContext } from "node:vm";
import { setFlagsFromString } from "node:v8";
import { describe, expect, it } from "vitest";
import { fillMemoryBytes, MEMORY_FILL32_WASM } from "../src/program/memory-fill";
import {
  drainRetainedInstances, noteKernelMemoryInstance, retainWasmInstancesUntilWorkerEnds,
} from "../src/program/wasm-instance-retention";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] A Worker on
// JavaScriptCore may end only after its drain has seen every instance it
// created on a shared memory collected. These tests check the two ways that
// can go wrong without any engine defect showing: a cache keeping a drained
// instance reachable, and an instantiation that never records itself.

function forceGc(): () => void {
  setFlagsFromString("--expose-gc");
  return runInNewContext("gc") as () => void;
}

describe("drainRetainedInstances", () => {
  it("finishes for a helper instance its cache keeps keyed by the kept memory", async () => {
    const gc = forceGc();
    retainWasmInstancesUntilWorkerEnds();
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
    // Large enough to take the Wasm fill, which caches one instance per memory.
    fillMemoryBytes(memory, 0, 8192, 7);
    expect(new Uint8Array(memory.buffer)[8191]).toBe(7);

    let drained = false;
    const drain = drainRetainedInstances([memory]).then(() => { drained = true; });
    for (let turn = 0; turn < 200 && !drained; turn++) {
      gc();
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(drained, "the memory-fill cache still holds its instance").toBe(true);
    await drain;
  });

  it("keeps the memory object an instance imports, not only another object for the same memory", async () => {
    const gc = forceGc();
    retainWasmInstancesUntilWorkerEnds();
    // A Worker receives the kernel memory in more than one message, and each
    // delivery makes its own Memory object. This one is reachable only
    // through its instance, as a spare's prepared kernel memory is.
    let memoryCollected = false;
    const watch = new FinalizationRegistry<number>(() => { memoryCollected = true; });
    (() => {
      const memory = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
      watch.register(memory, 0);
      const module = new WebAssembly.Module(MEMORY_FILL32_WASM);
      noteKernelMemoryInstance(new WebAssembly.Instance(module, { m: { m: memory } }), memory);
    })();

    let collectedBeforeDrained: boolean | undefined;
    const drain = drainRetainedInstances([]).then(() => { collectedBeforeDrained = memoryCollected; });
    for (let turn = 0; turn < 200 && collectedBeforeDrained === undefined; turn++) {
      gc();
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    await drain;
    expect(collectedBeforeDrained).toBe(false);
  });
});

// Every instantiation in host/src either records its instance for the drain
// or is listed here with why it needs none. A site that is neither fails, so
// a new helper on process or kernel memory cannot be forgotten.
const NEEDS_NO_DRAIN: Record<string, string> = {
  "host/src/program/process-trap.ts": "the trap module imports no memory",
  "host/src/program/fork-anyref-transit.ts": "the transit table module imports no memory",
  "host/src/program/fork-on-demand-resume.ts": "instantiateResumeCode checks and records each instance that imports a memory",
  "host/src/kernel/instance.ts": "the kernel Worker's kernel; that Worker does not retain instances",
  "host/src/kernel/process-memory-imports.ts": "the kernel Worker's comparator; that Worker does not retain instances",
  "host/src/kernel/group-memory-resources.ts": "the kernel Worker's scanner; that Worker does not retain instances",
  "host/src/kgpu/gpu-worker.ts": "a private, non-shared memory in the GPU Worker",
  "host/src/program/fork-resume-generator.ts": "a private, non-shared memory in the fork resume service's Worker",
  "host/src/program/retirement-checks.ts": "the rewriter's private, non-shared memory",
  "host/src/program/wasm-reader.ts": "the reader's private, non-shared memory in the kernel Worker or the fork resume service's Worker",
  "host/src/networking/web-gateway.ts": "the network gateway's private, non-shared memory in the kernel or Linux Worker",
  "host/src/direct/direct-kernel-instance.ts:trampoline()": "the trampoline imports only a function",
  "host/src/direct/direct-kernel-instance.ts:procSlots()": "the slot module imports nothing",
  "host/src/program/syscall-submit.ts:groupSubmitModule()": "the grouped submit module imports only functions and constants",
};

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE] An
// instance created while another thread grows its memory can start with an
// old size, so every instantiation on process memory goes through
// instantiateOnProcessMemory (host/src/program/instance-memory-size.ts) or is listed
// here with why no other thread can grow that memory meanwhile.
const NO_OTHER_THREAD_GROWS: Record<string, string> = {
  "host/src/program/wasi.ts:": "the module beside a WASI program, whose one thread waits for it",
  "host/src/program/main.ts:WebAssembly.instantiate(module, grouped ? ":
    "the first thread of a program that cannot fork, on its new memory (only a forking program has vfork children)",
  "host/src/program/memory-group-notification.ts:":
    "a group's memory has its whole extent from the start on JavaScriptCore",
};
/** Lines around a process-memory instantiation that must name the wrapper. */
const WRAPPER_WITHIN_LINES = 40;

/** Lines after an instantiation within which its record must follow. */
const RECORD_WITHIN_LINES = 45;

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return entry.name === "generated" ? [] : sources(path);
    return entry.name.endsWith(".ts") ? [path] : [];
  });
}

describe("shared-memory instance records", () => {
  it("covers every instantiation in the host", () => {
    const root = join(__dirname, "..", "..");
    const unrecorded: string[] = [];
    const unrepaired: string[] = [];
    const used = new Set<string>();
    const usedSingleThread = new Set<string>();
    for (const path of sources(join(root, "host", "src"))) {
      const file = relative(root, path);
      const lines = readFileSync(path, "utf8").split("\n");
      lines.forEach((line, index) => {
        if (line.trimStart().startsWith("//") || line.trimStart().startsWith("*")) return;
        if (!/new WebAssembly\.Instance\(|WebAssembly\.instantiate\(/.test(line)) return;
        const exemption = [`${file}:trampoline()`, `${file}:procSlots()`, `${file}:groupSubmitModule()`, file]
          .find((key) => key in NEEDS_NO_DRAIN && (key === file || line.includes(key.slice(file.length + 1))));
        if (exemption) { used.add(exemption); return; }
        const following = lines.slice(index, index + RECORD_WITHIN_LINES).join("\n");
        if (!/note(Process|Kernel)MemoryInstance\(/.test(following)) unrecorded.push(`${file}:${index + 1}: ${line.trim()}`);
        if (!/noteProcessMemoryInstance\(/.test(following)) return;
        const singleThread = Object.keys(NO_OTHER_THREAD_GROWS)
          .find((key) => key.startsWith(`${file}:`) && line.includes(key.slice(file.length + 1)));
        if (singleThread) { usedSingleThread.add(singleThread); return; }
        const around = lines.slice(Math.max(0, index - WRAPPER_WITHIN_LINES), index + WRAPPER_WITHIN_LINES).join("\n");
        if (!/instantiateOnProcessMemory(Async)?\(/.test(around)) unrepaired.push(`${file}:${index + 1}: ${line.trim()}`);
      });
    }
    expect(unrecorded).toEqual([]);
    expect(unrepaired).toEqual([]);
    expect([...usedSingleThread].sort(), "an exemption no longer matches a site")
      .toEqual(Object.keys(NO_OTHER_THREAD_GROWS).sort());
    expect([...used].sort(), "an exemption no longer matches a site").toEqual(Object.keys(NEEDS_NO_DRAIN).sort());
  });
});
