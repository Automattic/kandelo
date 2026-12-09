import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

// Kandelo's libc gives read-only stdio streams on regular files a larger
// read buffer that survives in-window seeks (see
// libc/musl-overlay/src/internal/kandelo_stdio_impl.h). The guest program
// checks the POSIX stdio behavior that must hold around it.
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const programs = [
  ["wasm32", join(repoRoot, "examples/stdio_read_buffer_test.wasm")],
  ["wasm64", join(repoRoot, "examples/stdio_read_buffer_test.wasm64.wasm")],
] as const;

describe("stdio read buffer", () => {
  it.each(programs)("%s keeps stdio read, seek and hand-off semantics", async (_arch, program) => {
    expect(existsSync(program), `${program} is built by host/test/global-setup.ts`).toBe(true);
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["stdio_read_buffer_test", "/tmp"],
      useDefaultRootfs: false,
      timeout: 120_000,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("PASS stdio read buffer");
    expect(result.stderr).toBe("");
  });
});
