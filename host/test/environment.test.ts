import { afterAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/environment.c", import.meta.url);
const programs = (["wasm32", "wasm64"] as const).map((arch) => [arch, compileSdkFixture(source, [], { arch })] as const);
afterAll(() => { for (const [, program] of programs) program.cleanup(); });

it.each(programs)("a program changes its environment and passes it on (%s)", async (_arch, { programPath }) => {
  const result = await runCentralizedProgram({
    programPath, argv: ["environment"], env: ["HOME=/home/test", "PATH=/usr/bin"],
    execPrograms: new Map([["/bin/environment", programPath]]), timeout: 30_000,
  });
  expect(result.stdout).toBe("ENVIRONMENT_PASS\n");
  expect(result.exitCode).toBe(0);
});
