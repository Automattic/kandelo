import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { NodeWorkerAdapter } from "../src/shared/worker-adapter";

describe("the stack of a program's Worker", () => {
  it("runs a deeply recursive Wasm workload inside the configured worker stack", async () => {
    const adapter = new NodeWorkerAdapter(
      new URL("./fixtures/deep-wasm-recursion-worker.mjs", import.meta.url),
    );
    const worker = adapter.createWorker({
      wasmPath: fileURLToPath(
        new URL("./fixtures/deep-wasm-recursion.wasm", import.meta.url),
      ),
      depth: 300_000,
    });

    try {
      const result = await new Promise<unknown>((resolve, reject) => {
        worker.on("message", resolve);
        worker.on("error", reject);
        worker.on("exit", (code) => {
          if (code !== 0) reject(new Error(`deep Wasm worker exited ${code}`));
        });
      });
      expect(result).toEqual({ result: 300_000 });
    } finally {
      await worker.terminate();
    }
  }, 20_000);

  it("supports the default four concurrent process-worker stack reservations", async () => {
    const adapter = new NodeWorkerAdapter(
      new URL("./fixtures/deep-wasm-recursion-worker.mjs", import.meta.url),
    );
    const wasmPath = fileURLToPath(
      new URL("./fixtures/deep-wasm-recursion.wasm", import.meta.url),
    );
    const workers = Array.from({ length: 4 }, () =>
      adapter.createWorker({ wasmPath, depth: 100_000 }));

    try {
      const results = await Promise.all(workers.map((worker) =>
        new Promise<unknown>((resolve, reject) => {
          worker.on("message", resolve);
          worker.on("error", reject);
          worker.on("exit", (code) => {
            if (code !== 0) reject(new Error(`deep Wasm worker exited ${code}`));
          });
        })));
      expect(results).toEqual(Array.from({ length: 4 }, () => ({ result: 100_000 })));
    } finally {
      await Promise.all(workers.map((worker) => worker.terminate()));
    }
  }, 20_000);
});
