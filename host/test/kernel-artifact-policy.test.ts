import { describe, expect, it } from "vitest";
import { CentralizedKernelWorker } from "../src/kernel-worker";
import { NodePlatformIO } from "../src/vfs/host-directories";

/** A module with one empty function, exported as `name`. */
function moduleExporting(name: string): ArrayBuffer {
  const nameBytes = [...new TextEncoder().encode(name)];
  const exportPayload = [1, nameBytes.length, ...nameBytes, 0, 0];
  return Uint8Array.from([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
    0x03, 0x02, 0x01, 0x00, // one function of that type
    0x07, exportPayload.length, ...exportPayload,
    0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b, // its empty body
  ]).buffer;
}

function kernelWorker(): CentralizedKernelWorker {
  return new CentralizedKernelWorker(
    { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true },
    new NodePlatformIO(),
  );
}

describe("kernel host program artifact policy", () => {
  it("checks each compiled module once and hands every launch the same result", async () => {
    const worker = kernelWorker();
    const bytes = moduleExporting("main");
    const module = await WebAssembly.compile(bytes);

    const first = worker.programArtifactPolicy(module, bytes);
    expect(first).toEqual(expect.objectContaining({ failures: [] }));
    expect(worker.programArtifactPolicy(module, bytes)).toBe(first);

    const other = await WebAssembly.compile(bytes);
    expect(worker.programArtifactPolicy(other, bytes)).not.toBe(first);
  });

  it("reports what the Worker refuses, for the Worker to refuse", async () => {
    const worker = kernelWorker();
    const bytes = moduleExporting("asyncify_start_unwind");
    const module = await WebAssembly.compile(bytes);

    expect(worker.programArtifactPolicy(module, bytes)?.failures)
      .toContain("contains asyncify_");
  });

  it("leaves the check to the Worker when the launch sends no module", () => {
    expect(kernelWorker().programArtifactPolicy(undefined, moduleExporting("main")))
      .toBeUndefined();
  });
});
