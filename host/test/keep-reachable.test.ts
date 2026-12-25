import { fileURLToPath } from "node:url";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { build } from "vite";
import { describe, expect, it } from "vitest";
import { keepReachable, keptReachable } from "../src/keep-reachable";

// A production bundle drops a variable that is only written, and what it
// held. These tests run the bundled code, because the source alone keeps it.

type Bundled = typeof import("../src/heap-safepoint")
  & typeof import("../src/process-memory")
  & typeof import("../src/wasm-instance-retention");

const source = (name: string) => JSON.stringify(fileURLToPath(new URL(`../src/${name}.ts`, import.meta.url)));
const ENTRY = "\0keep-reachable-entry";

async function bundle(): Promise<Bundled> {
  const built = await build({
    configFile: false,
    logLevel: "error",
    plugins: [{
      name: "entry",
      resolveId: (id) => id === ENTRY ? ENTRY : null,
      load: (id) => id === ENTRY ? `
        export { createHeapSafepointImport } from ${source("heap-safepoint")};
        export { createProcessMemoryRetirementPressureHook } from ${source("process-memory")};
        export { drainRetainedInstances, noteProcessMemoryInstance, retainWasmInstancesUntilWorkerEnds }
          from ${source("wasm-instance-retention")};` : null,
    }],
    build: { write: false, target: "esnext", rollupOptions: { input: ENTRY, preserveEntrySignatures: "strict" } },
  });
  if (Array.isArray(built) || !("output" in built)) throw new Error("expected one build output");
  return await import(/* @vite-ignore */ `data:text/javascript,${encodeURIComponent(built.output[0].code)}`);
}

describe("keepReachable", () => {
  it("replaces and releases what a slot holds", () => {
    const first = {};
    keepReachable("test", first);
    expect(keptReachable("test")).toBe(first);
    keepReachable("test", undefined);
    expect(keptReachable("test")).toBeUndefined();
  });

  it("holds each object its bundled users keep", async () => {
    const bundled = await bundle();

    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] The allocation is
    // what the safepoint is for.
    const safari = "Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.0 Safari/605.1.15";
    bundled.createHeapSafepointImport(safari)();
    expect(keptReachable("heap-safepoint")).toBeInstanceOf(ArrayBuffer);

    bundled.createProcessMemoryRetirementPressureHook(16)({
      retirementId: 1, retirementMode: "quiescent", ptrWidth: 4, maximumPages: 1, byteLength: 65536, trackedTargets: 1,
    });
    await expect.poll(() => keptReachable("process-memory-retirement-pressure")).toBeInstanceOf(ArrayBuffer);

    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] A
    // collected registry reports nothing, and the drain never ends.
    setFlagsFromString("--expose-gc");
    const gc = runInNewContext("gc") as () => void;
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    bundled.retainWasmInstancesUntilWorkerEnds();
    (() => {
      const empty = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
      bundled.noteProcessMemoryInstance(new WebAssembly.Instance(empty));
    })();
    let drained = false;
    const drain = bundled.drainRetainedInstances([memory]).then(() => { drained = true; });
    expect(keptReachable("wasm-instance-drain")).toBeInstanceOf(FinalizationRegistry);
    for (let turn = 0; turn < 200 && !drained; turn++) {
      gc();
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(drained).toBe(true);
    await drain;
    expect(keptReachable("wasm-instance-drain")).toBeUndefined();
  });
});
