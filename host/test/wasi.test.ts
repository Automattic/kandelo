/** WASI Preview 1 programs (crates/wasi). The browser half is
 * apps/browser-demos/test/wasi.spec.ts. */
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { compileWasiFixture } from "./support/compile-wasi-fixture";

const fixture = (name: string) => join(fileURLToPath(new URL("./fixtures/", import.meta.url)), name);

describe("a WASI program", () => {
  let calls: ReturnType<typeof compileWasiFixture>;
  let parent: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    calls = compileWasiFixture(new URL("./fixtures/wasi-calls.c", import.meta.url));
    parent = compileSdkFixture(new URL("./fixtures/wasi-parent.c", import.meta.url));
  }, 120_000);
  afterAll(() => {
    calls?.cleanup();
    parent?.cleanup();
  });

  describe.each([["the kernel Worker", false], ["the program's Worker", true]])("with calls served in %s", (_name, directSyscalls) => {
    it("can make every call", async () => {
      const { exitCode, stdout, stderr } = await runCentralizedProgram({
        programPath: calls.programPath,
        argv: ["wasi-calls"],
        directSyscalls,
        timeout: 60_000,
      });
      expect({ exitCode, stdout, stderr }).toEqual({ exitCode: 0, stdout: "PASS\n", stderr: "" });
    }, 90_000);

    it("can use what another program gave it", async () => {
      const { exitCode, stdout, stderr } = await runCentralizedProgram({
        programPath: parent.programPath,
        argv: ["wasi-parent", "/bin/wasi-calls"],
        execPrograms: new Map([["/bin/wasi-calls", calls.programPath]]),
        directSyscalls,
        timeout: 60_000,
      });
      expect({ exitCode, stdout, stderr }).toEqual({ exitCode: 23, stdout: "PASS\n", stderr: "" });
    }, 90_000);
  });

  it("can be written by hand", async () => {
    const hello = await runCentralizedProgram({ programPath: fixture("wasi-hello.wasm"), timeout: 10_000 });
    expect(hello).toMatchObject({ exitCode: 0, stdout: "Hello from WASI\n" });
    const args = await runCentralizedProgram({
      programPath: fixture("wasi-args.wasm"),
      argv: ["wasi-args", "test-argument-value"],
      timeout: 10_000,
    });
    expect(args).toMatchObject({ exitCode: 0, stdout: "test-argument-value\n" });
  });

  it("can seek past 2^53", async () => {
    const result = await runCentralizedProgram({ programPath: fixture("wasi-scalar-abi.wasm"), timeout: 10_000 });
    expect(result).toMatchObject({ exitCode: 0, stderr: "" });
  });
});
