import { afterAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/interrupt-after.c", import.meta.url);
const programs = (["wasm32", "wasm64"] as const).map((arch) => [arch, compileSdkFixture(source, [], { arch })] as const);
afterAll(() => { for (const [, program] of programs) program.cleanup(); });

it.each(programs)("ends a loop without system calls when its time is up (%s)", async (_arch, { programPath }) => {
  const result = await runCentralizedProgram({ programPath, argv: ["interrupt-after"], timeout: 30_000 });
  expect(result.stdout).toBe("INTERRUPT_AFTER_PASS\n");
  expect(result.exitCode).toBe(0);
});
