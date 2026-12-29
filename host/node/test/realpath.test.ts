import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const PROGRAMS = [
  ["wasm32", "programs/realpath.wasm"],
  ["wasm64", "programs/wasm64/realpath.wasm"],
] as const;

describe("realpath", () => {
  it.each(PROGRAMS)(
    "resolves symlinks, dot-dot and relative paths, and reports lookup errors (%s)",
    async (_arch, path) => {
      const result = await runCentralizedProgram({
        programPath: resolveBinary(path),
        argv: ["realpath"],
        useDefaultRootfs: false,
      });

      expect(result.exitCode, `stderr=${result.stderr}`).toBe(0);
      expect(result.stdout).toBe("PASS\n");
      expect(result.stderr).toBe("");
    },
    30_000,
  );
});
