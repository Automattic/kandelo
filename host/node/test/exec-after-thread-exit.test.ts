import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

// Exec waits for each Worker of the old image to stop. A thread that has just
// exited stops on its own and never takes exec's retirement path, so exec used
// to wait out its five-second limit for it.
describe("exec after a pthread exits", () => {
  it("does not wait out the retirement limit for the exited thread", async () => {
    const result = await runCentralizedProgram({
      programPath: resolveBinary("programs/exec-after-thread-exit.wasm"),
      argv: ["exec-after-thread-exit"],
      execPrograms: new Map([
        ["/bin/exec-child", resolveBinary("programs/exec-child.wasm")],
      ]),
      useDefaultRootfs: false,
      timeout: 60_000,
    });

    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    const slowest = Number(/slowest_ms=(\d+)/.exec(result.stdout)?.[1]);
    expect(slowest).toBeLessThan(2_500);
  }, 90_000);
});
