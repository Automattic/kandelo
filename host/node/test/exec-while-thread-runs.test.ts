import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

// Exec waits for each Worker of the old image to stop. A thread running guest
// code at the commit stops only when its next syscall is answered with the
// exec retirement marker. The host used to drop that late syscall, so exec
// waited out its five-second limit and then terminated the Worker. A thread
// whose pthread_create was waiting in kernel_clone at the commit got the
// marker but returned to guest code, and stalled exec the same way.
describe("exec while another thread runs", () => {
  it("retires the running thread at its next syscall", async () => {
    const result = await runCentralizedProgram({
      programPath: resolveBinary("programs/exec-while-thread-runs.wasm"),
      argv: ["exec-while-thread-runs"],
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
