import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const fixture = new URL("./fixtures/strcasestr.c", import.meta.url);
let program: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  program = compileSdkFixture(fixture, []);
}, 600_000);

afterAll(() => program?.cleanup());

it("strcasestr finds what the simple search finds, in linear time", async () => {
  const result = await runCentralizedProgram({
    programPath: program.programPath,
    argv: ["strcasestr"],
    useDefaultRootfs: false,
    timeout: 60_000,
  });
  expect(result.stderr).toBe("");
  expect(result.stdout).toBe("random strings: ok\nlong strings: ok\n");
  expect(result.exitCode).toBe(0);
}, 90_000);
