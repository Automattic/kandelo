import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

const getconf = tryResolveBinary("programs/posix-utils-lite/getconf.wasm");

describe.skipIf(!getconf)("posix-utils-lite getconf", () => {
  it.each(["_NPROCESSORS_ONLN", "NPROCESSORS_ONLN", "_NPROCESSORS_CONF", "NPROCESSORS_CONF"])(
    "reports the computer's processors for %s",
    async (name) => {
      const result = await runCentralizedProgram({
        programPath: getconf!,
        argv: ["getconf", name],
        cpuCount: 3,
        timeout: 30_000,
      });
      expect(result.stderr).toBe("");
      expect(result.exitCode).toBe(0);
      expect(result.stdout).toBe("3\n");
    },
  );
});
