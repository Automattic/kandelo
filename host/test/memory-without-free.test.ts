import { statSync } from "node:fs";
import { afterAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/memory-without-free.c", import.meta.url);

describe.each(["wasm32", "wasm64"] as const)("a %s program that never frees", (arch) => {
  const programs: ReturnType<typeof compileSdkFixture>[] = [];
  const build = (way: string, ...flags: string[]) => {
    const program = compileSdkFixture(source, [`-D${way}`, ...flags], { arch });
    programs.push(program);
    return program.programPath;
  };
  afterAll(() => programs.forEach((program) => program.cleanup()));

  it.each(["MALLOC", "POSIX_MEMALIGN", "ALIGNED_ALLOC", "MEMALIGN", "CALLOC", "REALLOC", "USABLE_SIZE", "ALIGNED_AND_CALLOC"])(
    "gets memory with %s", async (way) => {
      const { exitCode, stderr } = await runCentralizedProgram({ programPath: build(way), argv: [way], timeout: 60_000 });
      expect({ exitCode, stderr }).toEqual({ exitCode: 0, stderr: "" });
    }, 120_000);

  // musl's simple malloc is why such a program is small.
  it("does not get the real malloc for malloc alone", () => {
    const simple = statSync(build("MALLOC")).size, real = statSync(build("REALLOC")).size;
    expect(simple).toBeLessThan(real - 2000);
  }, 120_000);
});
