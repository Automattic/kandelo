import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeAll, describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { readWasmImportDescriptors } from "../../src/constants";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodeKernelHost } from "../src/node-kernel-host";
import { programFacts, sharedProgramFacts } from "../../src/program-facts";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { compileSdkFixture } from "../../test/support/compile-sdk-fixture";
import { groupedFixture } from "../../test/support/grouped-fixture";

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

describe("what a kernel worker reads of a program", () => {
  let cache: CentralizedKernelWorker["wasmModules"];
  beforeAll(async () => {
    const kernel = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true }, new NodePlatformIO());
    await kernel.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
    cache = kernel.wasmModules;
  });

  it("is read once for each compiled module and shared by every launch", async () => {
    const bytes = moduleExporting("main");
    const module = await cache.programModule(bytes);
    expect(programFacts(module)).toMatchObject({ failures: [], abiMarkerMissing: true, canFork: false, loader: null });
    const shared = sharedProgramFacts(module);
    expect(await cache.programModule(bytes)).toBe(module);
    expect(sharedProgramFacts(module)).toBe(shared);
  });

  it("has the imports of built programs, and a type for each function", async () => {
    const examples = resolve(import.meta.dirname, "../../../examples");
    const programs = readdirSync(examples).filter((name) => name.endsWith(".wasm")).slice(0, 40);
    expect(programs.length).toBeGreaterThan(0);
    for (const name of programs) {
      const bytes = Uint8Array.from(readFileSync(resolve(examples, name))).buffer;
      const facts = programFacts(await cache.programModule(bytes.slice(0)));
      const imports = readWasmImportDescriptors(bytes);
      expect(facts.imports, name).toEqual(imports);
      expect(facts.functionImports.map(({ module, name }) => ({ module, name, kind: "function" })), name)
        .toEqual(imports.filter(({ kind }) => kind === "function"));
      expect(facts.functionImports.every(({ signature }) => signature !== undefined), name).toBe(true);
    }
  }, 120_000);

  it("knows a program translated for a memory group", async () => {
    const program = compileSdkFixture(new URL("../../test/fixtures/direct-syscall-probe.c", import.meta.url));
    try {
      const translated = groupedFixture(new Uint8Array(readFileSync(program.programPath)));
      const module = await cache.programModule(Uint8Array.from(translated).buffer);
      expect(programFacts(module)).toMatchObject({ grouped: true, failures: [] });
    } finally {
      program.cleanup();
    }
  }, 120_000);

  it("refuses bytes that the kernel would refuse as a file, before a process runs them", async () => {
    const host = new NodeKernelHost({});
    try {
      await host.init();
      await expect(host.spawn(moduleExporting("asyncify_start_unwind"), ["old"]))
        .rejects.toThrow("refusing unsafe program artifact before execution: contains asyncify_");
    } finally {
      await host.destroy();
    }
  }, 120_000);
});
