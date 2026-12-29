import { describe, expect, it } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { PATHCONF_NAMES } from "../../src/generated/abi";
import { backendPathconf } from "../../src/pathconf";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { ensureWasm64ExampleFixture } from "../../test/wasm64-example-fixture";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../../..");

describe("pathconf capability values", () => {
  const memoryProfile = {
    supportsSymlinks: true,
    timestampResolutionNs: 1_000_000,
  };
  const opfsProfile = {
    supportsSymlinks: false,
    timestampResolutionNs: null,
  };

  it("keeps the generated name table complete and unique", () => {
    expect(Object.keys(PATHCONF_NAMES)).toHaveLength(24);
    expect(new Set(Object.values(PATHCONF_NAMES)).size).toBe(24);
    expect(Math.min(...Object.values(PATHCONF_NAMES))).toBe(0);
    expect(Math.max(...Object.values(PATHCONF_NAMES))).toBe(23);
  });

  it("answers only the two names a JavaScript backend can source", () => {
    // Everything else is the kernel's: `filesystem_pathconf_value` in
    // crates/runtime-core/src/syscalls.rs is the single authority, and a host
    // that answered those names here would be a second one.
    expect(backendPathconf(PATHCONF_NAMES.POSIX2_SYMLINKS, memoryProfile))
      .toBe(1);
    expect(backendPathconf(PATHCONF_NAMES.POSIX2_SYMLINKS, opfsProfile))
      .toBeNull();
    expect(backendPathconf(PATHCONF_NAMES.TIMESTAMP_RESOLUTION, memoryProfile))
      .toBe(1_000_000);
    expect(backendPathconf(PATHCONF_NAMES.TIMESTAMP_RESOLUTION, opfsProfile))
      .toBeNull();
  });

  it("refuses every kernel-owned name with ENOSYS rather than restating it", () => {
    for (
      const name of [
        PATHCONF_NAMES.NAME_MAX,
        PATHCONF_NAMES.PATH_MAX,
        PATHCONF_NAMES.NO_TRUNC,
        PATHCONF_NAMES.CHOWN_RESTRICTED,
        PATHCONF_NAMES.LINK_MAX,
        PATHCONF_NAMES.FILESIZEBITS,
        PATHCONF_NAMES.PIPE_BUF,
        PATHCONF_NAMES.ASYNC_IO,
        PATHCONF_NAMES.MAX_CANON,
        PATHCONF_NAMES.VDISABLE,
        999,
      ]
    ) {
      expect(() => backendPathconf(name, memoryProfile), String(name))
        .toThrow(/ENOSYS/);
    }
  });
});

describe("pathconf guest ABI", () => {
  it.each([".wasm", ".wasm64.wasm"])(
    "preserves values, errno, and pointer safety (%s)",
    async (suffix) => {
      if (suffix === ".wasm64.wasm") {
        ensureWasm64ExampleFixture("pathconf_test.c");
      }
      const result = await runCentralizedProgram({
        programPath: join(repoRoot, `examples/pathconf_test${suffix}`),
        argv: ["pathconf-test"],
        timeout: 15_000,
        useDefaultRootfs: false,
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toContain("PATHCONF_PASS");
      expect(result.stderr).toBe("");
    },
  );
});
