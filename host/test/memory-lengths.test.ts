import { afterAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const program = compileSdkFixture(new URL("./fixtures/memory-lengths.c", import.meta.url), [], { arch: "wasm64" });
afterAll(() => program.cleanup());

it("says that memory is not there when a 64-bit program names more than there can be", async () => {
  const result = await runCentralizedProgram({ programPath: program.programPath, argv: ["memory-lengths"], timeout: 30_000 });
  expect(result.stderr).toBe("");
  expect(result.stdout).toBe("MEMORY_LENGTHS_PASS\n");
  expect(result.exitCode).toBe(0);
});
