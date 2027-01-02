/**
 * A process whose Worker the host cannot start ends like a process the
 * system killed, not the computer.
 *
 * Chromium throws `DataCloneError: Data cannot be cloned, out of memory` from
 * the start message when many processes launch at once; a Worker constructor
 * can also throw. Either used to escape the kernel's deferred start and stop
 * the whole kernel. Now only that process dies, of the signal the kernel
 * decides for a refused start (SIGKILL).
 */
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { runCentralizedProgram } from "./centralized-test-helper";

const refusalBinary = tryResolveBinary("programs/spawn-worker-start-refusal.wasm");

describe("posix_spawn child whose Worker cannot start", () => {
  it.skipIf(!refusalBinary)(
    "dies of SIGKILL for its parent's waitpid while the kernel keeps running",
    async () => {
      const result = await runCentralizedProgram({
        programPath: refusalBinary!,
        argv: ["spawn-worker-start-refusal"],
        env: ["KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once"],
        execPrograms: new Map([
          ["/bin/spawn-worker-start-refusal", refusalBinary!],
        ]),
        useDefaultRootfs: false,
        timeout: 20_000,
      });

      // The parent received SIGCHLD and reaped a SIGKILL death, then a later
      // spawn on the same computer started and exited normally.
      expect(result.stdout).toContain("REFUSED: signaled sig=9");
      expect(result.stdout).toContain("SECOND: exited status=7");
      expect(result.stdout).toContain("PASS: SPAWN_WORKER_START_REFUSAL");
      expect(result.exitCode).toBe(0);
      // The host says which process it could not start, and why.
      expect(result.hostDiagnostics).toEqual([
        expect.objectContaining({
          source: "posix_spawn Worker start",
          status: 128 + 9,
          message: expect.stringMatching(
            /pid=\d+: Worker could not start: .*injected posix_spawn Worker start failure/,
          ),
        }),
      ]);
    },
  );
});
