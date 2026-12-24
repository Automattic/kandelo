import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A process has a WebAssembly.Memory of its own. The kernel assigns its
// addresses, but needs no memory of its own at them.
let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => { program = compileSdkFixture(new URL("./fixtures/guest-memory-growth.c", import.meta.url)); }, 120_000);
afterAll(() => program?.cleanup());

it("does not grow the kernel's memory with a program's", async () => {
  const result = await runCentralizedProgram({ programPath: program.programPath, captureSpawnScratchStats: true });
  expect(result, JSON.stringify(result)).toMatchObject({ exitCode: 0, stdout: "ok\n", stderr: "" });
  // The program used 128 MiB, 2048 pages.
  expect(result.kernelMemoryPages).toBeLessThan(1024);
}, 60_000);
