import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

// A compiler takes a file with a name it doesn't know as a link input, and
// makes a program from any input it can translate, as on macOS, Linux and the
// BSDs. The SDK's driver knew a few names only, and passed a command with none
// of them to clang as it was. That link failed: "cannot open
// .../wasm32-unknown-unknown/libclang_rt.builtins.a".
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const sdkBin = join(repoRoot, "sdk", "bin");
const source = "int main(void) { return 42; }\n";

describe("inputs of one command that makes a program", () => {
  let dir: string;
  const run = (tool: string, args: string[], input = "") =>
    execFileSync(join(sdkBin, `wasm32-kandelo-${tool}`), args, { cwd: dir, stdio: "pipe", input });

  beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), "kandelo-compiler-inputs-"));
    for (const name of ["prog.c", "prog.C", "prog", "prog.txt"]) {
      writeFileSync(join(dir, name), source);
    }
    run("cc", ["-c", "prog.c", "-o", "prog.xo"]);
    run("cc", ["-S", "prog.c", "-o", "prog.s"]);
    run("cc", ["-S", "-emit-llvm", "prog.c", "-o", "prog.ll"]);
    run("cc", ["-c", "-emit-llvm", "prog.c", "-o", "prog.bc"]);
  }, 60_000);
  afterAll(() => rmSync(dir, { recursive: true, force: true }));

  it.each([
    ["an object with an unknown name", "cc", ["prog.xo"]],
    ["assembly", "cc", ["prog.s"]],
    ["LLVM IR as text", "cc", ["prog.ll"]],
    ["LLVM IR as bitcode", "cc", ["prog.bc"]],
    // The program needs nothing from libc++, a package of its own.
    ["C++ named .C", "c++", ["-nostdlib++", "prog.C"]],
    ["a file whose language -x names", "cc", ["-x", "c", "prog"]],
    ["the same with -x joined", "cc", ["-xc", "prog.txt"]],
    ["standard input", "cc", ["-x", "c", "-"]],
  ])("%s", async (_name, tool, args) => {
    run(tool, [...args, "-o", "out.wasm"], source);
    const result = await runCentralizedProgram({
      programPath: join(dir, "out.wasm"),
      argv: ["out"],
      useDefaultRootfs: false,
      timeout: 10_000,
    });
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(42);
  }, 30_000);

  it("a shared library from an object with an unknown name", () => {
    run("cc", ["-fPIC", "-c", "prog.c", "-o", "lib.xo"]);
    run("cc", ["-o", "lib.so", "lib.xo", "-shared"]);
    const module = new WebAssembly.Module(readFileSync(join(dir, "lib.so")));
    expect(WebAssembly.Module.customSections(module, "dylink.0")).toHaveLength(1);
  });

  it("a header makes a precompiled header, not a program", () => {
    writeFileSync(join(dir, "all.h"), "int f(void);\n");
    run("cc", ["all.h", "-o", "all.pch"]);
    expect(readFileSync(join(dir, "all.pch")).subarray(0, 4).toString()).toBe("CPCH");
  });
});
