import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

describe("a program's thread limit", () => {
  it("fails one thread more with EAGAIN and has room again after a join", async () => {
    const result = await runCentralizedProgram({
      programPath: resolveBinary("programs/thread-limit.wasm"),
      argv: ["thread-limit"],
      useDefaultRootfs: false,
      timeout: 30_000,
    });
    expect(result.stderr).toBe("");
    expect(result.stdout).toBe("THREAD_LIMIT_PASS\n");
    expect(result.exitCode).toBe(0);
  }, 40_000);
});
