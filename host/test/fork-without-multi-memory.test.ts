import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { readWasmImportDescriptors } from "../src/shared/constants";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import {
  buildForkSideFixture, FORK_ON_DEMAND_ARGS, FORK_SIDE_CASES, FORK_SIDE_LIBRARY_PATH,
} from "./support/fork-side-module-fixtures";

// Safari can run modules with two memories since 27.3, Kandelo's programs
// since 18.4 (docs/browser-support.md). In the versions between, fork and the
// loader reach the kernel's memory in JavaScript (host/src/direct/script-bridge.ts).
// No engine that the tests run in lacks multi-memory, so these switch it off.
// The code generated to resume a fork must do without it as well; a test in
// crates/fork-resume/tests/differential.rs checks that.
const SWITCH = "KANDELO_TEST_NO_MULTI_MEMORY";
beforeEach(() => { process.env[SWITCH] = "1"; });
afterEach(() => { delete process.env[SWITCH]; });

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/fork-each-way.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 300_000);
afterAll(() => program?.cleanup());

describe("in an engine without multi-memory", () => {
  it.each([false, true])("a program forks each way (in a memory group: %s)", async (grouped) => {
    const result = await runCentralizedProgram({
      programPath: program.programPath, argv: ["fork-each-way", ...(grouped ? ["no-vfork"] : [])], useDefaultRootfs: false, grouped, timeout: 60_000, captureDirectSyscallCounts: true,
    });
    expect(result.stdout, `${result.stderr}${JSON.stringify(result.hostDiagnostics)}`).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    // The switch reached the programs' Workers: with multi-memory these
    // programs make some of their system calls there.
    expect((result.directSyscallCounts ?? []).filter(({ direct }) => direct > 0)).toEqual([]);
  // The first grouped program after a change of the SDK also builds its tool.
  }, 300_000);

  it("a library that a program opened forks", async () => {
    const { library, main, contains } = FORK_SIDE_CASES[0]!;
    const fixture = buildForkSideFixture(library, main, FORK_ON_DEMAND_ARGS);
    try {
      const result = await runCentralizedProgram({
        programPath: fixture.programPath, argv: ["fork-side", FORK_SIDE_LIBRARY_PATH],
        execPrograms: new Map([[FORK_SIDE_LIBRARY_PATH, fixture.libraryPath]]), useDefaultRootfs: false, timeout: 60_000,
      });
      expect(result.exitCode, `${result.stdout}${result.stderr}`).toBe(0);
      for (const text of contains) expect(result.stdout).toContain(text);
    } finally {
      fixture.cleanup();
    }
  }, 150_000);
});

/** Files with modules that import two memories, and what an engine that refuses them does instead. */
const TWO_MEMORIES: Record<string, string> = {
  "host/src/direct/direct-kernel-instance.ts": "script-bridge.ts copies in JavaScript",
  "host/src/generated/process-snapshot-comparator-bytes.ts": "getSnapshotComparatorModule asks the engine; the kernel compares a copy",
};

/** The modules that a source file holds as base64 text or as a list of bytes. */
function modulesIn(source: string): Uint8Array[] {
  const texts = [...source.matchAll(/"(AGFzb[A-Za-z0-9+/=]+)"/g)].map(([, text]) => new Uint8Array(Buffer.from(text!, "base64")));
  const lists = [...source.matchAll(/\[\s*((?:0x[0-9a-f]+|\d+)(?:\s*,\s*(?:0x[0-9a-f]+|\d+))+)\s*,?\s*\]/gi)]
    .map(([, list]) => Uint8Array.from(list!.split(","), Number))
    .filter((bytes) => bytes.length >= 8 && bytes[0] === 0 && bytes[1] === 0x61 && bytes[2] === 0x73 && bytes[3] === 0x6d);
  return [...texts, ...lists];
}

it("every module with two memories has a way around it", () => {
  const root = join(import.meta.dirname, "../..");
  const files = readdirSync(join(root, "host/src"), { recursive: true, encoding: "utf8" }).filter((file) => file.endsWith(".ts"));
  const found = files.map((file) => join(root, "host/src", file)).filter((path) =>
    modulesIn(readFileSync(path, "utf8")).some((bytes) =>
      readWasmImportDescriptors(bytes.buffer as ArrayBuffer).filter(({ kind }) => kind === "memory").length > 1));
  expect(found.map((path) => relative(root, path)).sort()).toEqual(Object.keys(TWO_MEMORIES).sort());
});
