import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { runInNewContext } from "node:vm";
import { setFlagsFromString } from "node:v8";
import { describe, expect, it } from "vitest";
import { fillMemoryBytes } from "../src/memory-fill";
import { drainRetainedInstances, RelayedMemoryCollector, retainWasmInstancesUntilWorkerEnds } from "../src/wasm-instance-retention";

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
});

describe("RelayedMemoryCollector", () => {
  // The Worker supervisor relays each Worker's init; the process memory in it
  // must not stay alive in the supervisor's realm, which rarely collects.
  it("lets the memories in a relayed message be collected", async () => {
    const gc = forceGc();
    const kernelMemory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    const collector = new RelayedMemoryCollector();
    collector.useMemory(kernelMemory);
    // Nested as in an init: the process memory and the in-thread kernel's.
    (() => collector.relayed({ type: "centralized_init", memory: new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true }),
      direct: { memory: new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true }) } }))();
    expect(collector.pending).toBe(2);
    for (let turn = 0; turn < 200 && collector.pending > 0; turn++) {
      gc();
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(collector.pending, "a relayed memory stayed reachable").toBe(0);
  });

  it("does not hold a relayed memory, and stops without a memory to clone", async () => {
    const gc = forceGc();
    const collector = new RelayedMemoryCollector();
    (() => collector.relayed([new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true })]))();
    expect(collector.pending).toBe(1);
    for (let turn = 0; turn < 200 && collector.pending > 0; turn++) {
      gc();
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(collector.pending).toBe(0);
    collector.relayed({ nothing: new Uint8Array(4) });
    expect(collector.pending).toBe(0);
  });
});

// Every instantiation in host/src either records its instance for the drain
// or is listed here with why it needs none. A site that is neither fails, so
// a new helper on process or kernel memory cannot be forgotten.
const NEEDS_NO_DRAIN: Record<string, string> = {
  "host/src/fork-worker-import-exceptions.ts": "the trap module imports no memory",
  "host/src/fork-anyref-transit.ts": "the transit table module imports no memory",
  "host/src/program-policy-worker.ts": "a private, non-shared memory in the policy Worker",
  "host/src/group-memory-resources.ts": "the kernel Worker's scanner; that Worker does not retain instances",
  "host/src/kgpu/gpu-worker.ts": "a private, non-shared memory in the GPU Worker",
  "host/src/direct/direct-kernel-instance.ts:trampoline()": "the trampoline imports only a function",
  "host/src/direct/direct-kernel-instance.ts:procSlots()": "the slot module imports nothing",
};

/** Lines after an instantiation within which its record must follow. */
const RECORD_WITHIN_LINES = 25;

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
    const used = new Set<string>();
    for (const path of sources(join(root, "host", "src"))) {
      const file = relative(root, path);
      const lines = readFileSync(path, "utf8").split("\n");
      lines.forEach((line, index) => {
        if (line.trimStart().startsWith("//") || line.trimStart().startsWith("*")) return;
        if (!/new WebAssembly\.Instance\(|WebAssembly\.instantiate\(/.test(line)) return;
        const exemption = [`${file}:trampoline()`, `${file}:procSlots()`, file]
          .find((key) => key in NEEDS_NO_DRAIN && (key === file || line.includes(key.slice(file.length + 1))));
        if (exemption) { used.add(exemption); return; }
        const following = lines.slice(index, index + RECORD_WITHIN_LINES).join("\n");
        if (!/note(Process|Kernel)MemoryInstance\(/.test(following)) unrecorded.push(`${file}:${index + 1}: ${line.trim()}`);
      });
    }
    expect(unrecorded).toEqual([]);
    expect([...used].sort(), "an exemption no longer matches a site").toEqual(Object.keys(NEEDS_NO_DRAIN).sort());
  });
});
