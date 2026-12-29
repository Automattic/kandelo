import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { NodeKernelHost } from "../src/node-kernel-host";
import { resolveBinary } from "../src/binary-resolver";
import { parseFilesystemMemory, validateFilesystemMemoryBounds } from "../../test/fixtures/filesystem-memory";
import type { StorageMemoryUsage } from "../../src/vfs/storage-memory-budget";
import { pressureImage, PRESSURE_COLD_BYTES, PRESSURE_SAMPLE_OFFSETS, PRESSURE_SEED_FILES, pressureColdByte, pressureSeedPath }
  from "../../test/fixtures/pressure-image";

const kernel = new Uint8Array(readFileSync(resolveBinary("kernel.wasm")));

it("a small kernel keeps a large namespace, mappings, writeback and streamed snapshots", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-checked-pressure-"));
  let active: NodeKernelHost | undefined;
  const phases: Array<{ phase: string; kernelMaxPages: number; pages: number; elapsedMs: number; output: string }> = [];
  const memory: Array<{ phase: string; stage: string; admission: ReturnType<typeof parseFilesystemMemory>; host: StorageMemoryUsage; pages: number }> = [];
  try {
    const original = pressureImage(directory);
    const snapshot = join(directory, "snapshot.kandelo-disk");
    expect(statSync(original).size).toBeGreaterThan(PRESSURE_COLD_BYTES);
    for (const phase of ["write", "reopen", "snapshot", "snapshot-reopen"]) {
      const source = phase.startsWith("snapshot") ? snapshot : original;
      // A first start keeps the image's whole file list in memory, and that of
      // the snapshot does not fit a kernel of 128 MiB.
      const kernelMaxPages = phase.startsWith("snapshot") ? 3072 : 2048;
      const started = performance.now();
      let output = "";
      const accept = (_pid: number, bytes: Uint8Array) => { output = (output + new TextDecoder().decode(bytes)).slice(-16384); };
      active = new NodeKernelHost({ rootfsImageFile: source,
        kernelMaxPages, maxPages: 1024, maxWorkers: 1,
        experimentalResizablePersistencePath: join(directory, phase.startsWith("snapshot") ? "snapshot-computer" : "computer"),
        requireExistingRootfsPersistence: phase.endsWith("reopen"), onStdout: accept, onStderr: accept });
      await active.init(kernel.buffer);
      const observeMemory = async (stage: string) => {
        const previousOutput = output;
        output = "";
        const observer = await active!.spawnFromVfs("/bin/pressure", ["pressure", "memory"]);
        expect(await observer.exit, output).toBe(0);
        const admission = parseFilesystemMemory(output);
        validateFilesystemMemoryBounds(admission);
        output = previousOutput;
        const host = await active!.getStorageMetadataMemoryUsage();
        const pages = await active!.getKernelMemoryPages();
        expect(pages).toBeLessThanOrEqual(kernelMaxPages);
        memory.push({ phase, stage, admission, host, pages });
      };
      await observeMemory("initialized");
      const process = await active.spawnFromVfs("/bin/pressure", ["pressure", phase === "write" ? "write" : "verify"]);
      expect(await process.exit, output).toBe(0);
      expect(output).toContain("AGGREGATE_PRESSURE_VERIFIED");
      await observeMemory("workload-complete");
      expect((await active.statVfsPath("/cold"))?.size).toBe(PRESSURE_COLD_BYTES);
      for (const offset of PRESSURE_SAMPLE_OFFSETS) {
        expect(await active.readFileRangeFromVfs("/cold", offset, 257)).toEqual(
          Uint8Array.from({ length: 257 }, (_, index) => pressureColdByte(offset + index)));
      }
      const entries = await active.readDirFromVfs("/seed");
      expect(entries?.length).toBe(PRESSURE_SEED_FILES);
      const names = new Set(Array.from({ length: PRESSURE_SEED_FILES }, (_, index) => pressureSeedPath(index).slice(6)));
      for (const entry of entries!) {
        expect(names.delete(entry.name)).toBe(true);
        expect(entry.mode & 0o777).toBe(0o640);
        expect(entry.size).toBe(0);
      }
      expect(names.size).toBe(0);
      if (phase === "snapshot") await active.writeFileToVfs("/snapshot-only", new TextEncoder().encode("snapshot"), 0o600);
      if (phase === "snapshot-reopen") {
        expect(new TextDecoder().decode((await active.readFileFromVfs("/snapshot-only"))!)).toBe("snapshot");
      }
      if (phase === "write") {
        await active.exportRootfsImageToFile(snapshot);
        await observeMemory("snapshot-export-complete");
      }
      const pages = await active.getKernelMemoryPages();
      expect(pages).toBeLessThanOrEqual(kernelMaxPages);
      phases.push({ phase, kernelMaxPages, pages, elapsedMs: performance.now() - started, output });
      await active.destroy();
      expect(active.getPersistenceShutdownFailure()).toBeNull();
      active = undefined;
    }
    console.info("aggregate pressure", JSON.stringify({ physicalBytes: statSync(original).size,
      seedFiles: PRESSURE_SEED_FILES, phases, memory }));
  } finally {
    await active?.destroy();
    if (active?.getPersistenceShutdownFailure() == null) rmSync(directory, { recursive: true, force: true });
    else console.error(`Retained pressure storage after unproven shutdown: ${directory}`);
  }
}, 600_000);
