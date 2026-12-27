import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { CentralizedKernelWorker } from "../src/kernel-worker";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { groupedFixture } from "./support/grouped-fixture";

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

    const first = worker.programArtifactPolicy(module, bytes, false);
    expect(first).toEqual(expect.objectContaining({ failures: [] }));
    expect(worker.programArtifactPolicy(module, bytes, false)).toBe(first);

    const other = await WebAssembly.compile(bytes);
    expect(worker.programArtifactPolicy(other, bytes, false)).not.toBe(first);
  });

  it("reports what the Worker refuses, for the Worker to refuse", async () => {
    const worker = kernelWorker();
    const bytes = moduleExporting("asyncify_start_unwind");
    const module = await WebAssembly.compile(bytes);

    expect(worker.programArtifactPolicy(module, bytes, false).failures)
      .toContain("contains asyncify_");
  });

  it("accepts a program translated for a memory group only there", async () => {
    const program = compileSdkFixture(new URL("./fixtures/direct-syscall-probe.c", import.meta.url));
    try {
      const translated = groupedFixture(new Uint8Array(readFileSync(program.programPath)));
      const bytes = Uint8Array.from(translated).buffer;
      // This kernel is not loaded, so it has no ABI for the program's to match.
      const check = async (grouped: boolean) =>
        kernelWorker().programArtifactPolicy(await WebAssembly.compile(bytes), bytes, grouped).failures
          .filter((failure) => !failure.startsWith("ABI "));
      expect(await check(true)).toEqual([]);
      expect(await check(false)).not.toEqual([]);
    } finally {
      program.cleanup();
    }
  }, 120_000);
});
