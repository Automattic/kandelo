import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

// With -fcommon or __attribute__((common)), C files may each define the same
// variable without a value and share it, as on macOS, Linux and the BSDs.
// WebAssembly has no common symbols, so the SDK's compiler plugin makes them
// weak (sdk/src/plugin/KandeloCallTypes.cpp, CommonSymbolPass). Before it did,
// clang stopped with "common symbols are not yet implemented for Wasm".
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
// Absolute path, never a bare `wasm32-kandelo-cc`: a bare name resolves through
// PATH and can pick up a different worktree's SDK.
const sdkCc = join(repoRoot, "sdk", "bin", "wasm32-kandelo-cc");

const main = `
#include <stdio.h>
int shared;
int valued;
int marked __attribute__((common));
void set(void);
int main(void) {
  int before = shared + marked;
  set();
  printf("before=%d shared=%d valued=%d marked=%d\\n", before, shared, valued, marked);
  return 0;
}
`;
const other = `
int shared;
int valued = 5;
int marked __attribute__((common));
void set(void) { shared = 3; marked = 4; }
`;

describe("common symbols", () => {
  it.each(["-O0", "-O2"])("definitions without a value are one variable at %s", async (opt) => {
    const dir = mkdtempSync(join(tmpdir(), "kandelo-common-symbols-"));
    try {
      writeFileSync(join(dir, "main.c"), main);
      writeFileSync(join(dir, "other.c"), other);
      const program = join(dir, "common.wasm");
      execFileSync(
        sdkCc,
        [opt, "-fcommon", join(dir, "main.c"), join(dir, "other.c"), "-o", program],
        { cwd: repoRoot, stdio: "pipe" },
      );
      const result = await runCentralizedProgram({
        programPath: program,
        argv: ["common"],
        useDefaultRootfs: false,
        timeout: 10_000,
      });
      expect(result.stdout + result.stderr).toBe("before=0 shared=3 valued=5 marked=4\n");
      expect(result.exitCode).toBe(0);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
