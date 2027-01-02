import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { SIGILL, SIGSEGV, signalExitStatus } from "../src/program/trap-signals";
import { runCentralizedProgram } from "./centralized-test-helper";
import { sdkTool } from "./support/sdk-tool";

// A C call through a function pointer without a prototype may pass more
// arguments than the function takes. macOS, Linux and the BSDs run it; a
// WebAssembly call_indirect traps. The SDK's compiler plugin makes such a
// call pass only the arguments the function takes
// (docs/sdk-workarounds.md, `unprototyped-call`).
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const fixture = join(repoRoot, "host/test/fixtures/unprototyped-calls.c");
const forkInstrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
const hasSysroot64 = existsSync(join(repoRoot, "sysroot64/lib/libc.a"));

let dir: string;
beforeAll(() => { dir = mkdtempSync(join(tmpdir(), "kandelo-unprototyped-")); });
afterAll(() => { rmSync(dir, { recursive: true, force: true }); });

const programs = new Map<string, { path: string; instrumenter: string }>();
function program(arch: "32" | "64", opt: string, flags: string[] = []) {
  const key = ["calls", arch, opt, ...flags].join("");
  let built = programs.get(key);
  if (!built) {
    const raw = join(dir, `${key}.raw.wasm`);
    const path = join(dir, `${key}.wasm`);
    // Absolute path: a bare name can resolve to another worktree's SDK.
    execFileSync(join(repoRoot, "sdk/bin", sdkTool(`wasm${arch}`, "cc")),
      ["-std=gnu17", opt, "-Wno-deprecated-non-prototype", ...flags, fixture, "-o", raw], { cwd: repoRoot, stdio: "pipe" });
    // As the package installer does; the fixture forks.
    const instrumenter = execFileSync("bash", ["-c", '"$0" "$@" 2>&1', forkInstrument, raw, "-o", path],
      { cwd: repoRoot, encoding: "utf8" });
    built = { path, instrumenter };
    programs.set(key, built);
  }
  return built;
}

async function run(path: string, ...args: string[]) {
  return runWith(path, args);
}

async function runWith(path: string, args: string[], options: object = {}) {
  const result = await runCentralizedProgram({
    programPath: path, argv: ["calls", ...args], useDefaultRootfs: false, timeout: 20_000, ...options,
  });
  return { exitCode: result.exitCode, stdout: result.stdout };
}

const ACCEPTED = `one_int arg
none_int
knr 3 arg
one arg
none
one_int arg
none_int
ret_i64
ret_f32
ret_f64
ret_f64
two 1 2.5
wide 1099511627776
by_value 5 8
none_int
result 41
dbl 9
result 4.5
make
result 1 4
none
evaluated 2
jump
longjmp 3
`;

describe.each([["32"], ["64"]] as const)("wasm%s calls through unprototyped pointers", (arch) => {
  const test = arch === "64" && !hasSysroot64 ? it.skip : it;

  test.each(["-O0", "-O2", "-Os"])("drop the arguments the function does not take at %s", async (opt) => {
    expect(await run(program(arch, opt).path, "accepted")).toEqual({ exitCode: 0, stdout: ACCEPTED });
  }, 120_000);

  test.each(["-O0", "-O2"])("can fork inside the called function at %s", async (opt) => {
    expect(await run(program(arch, opt).path, "fork"))
      .toEqual({ exitCode: 0, stdout: "child\nparent 9\nback\n" });
  }, 120_000);

  test("work on a thread", async () => {
    expect(await run(program(arch, "-O2").path, "thread"))
      .toEqual({ exitCode: 0, stdout: "none_int\none_int arg\n" });
  }, 120_000);

  test("work inside a shared library", async () => {
    const source = join(dir, `library${arch}.c`);
    const library = join(dir, `library${arch}.so`);
    writeFileSync(source, `
      #include <stdio.h>
      typedef int Function ();
      void lib_none (void) { puts ("lib_none"); }
      void call (Function *f, char *s) { (*f) (s); }
    `);
    execFileSync(join(repoRoot, "sdk/bin", sdkTool(`wasm${arch}`, "cc")),
      ["-std=gnu17", "-shared", "-fPIC", "-O2", "-Wno-deprecated-non-prototype", source, "-o", library], { cwd: repoRoot, stdio: "pipe" });
    execFileSync(forkInstrument, ["--entry", "env.fork", library, "-o", library], { cwd: repoRoot, stdio: "pipe" });
    const { path } = program(arch, "-O2", ["-DLIBRARY", "-ldl", "-Wl,--export-dynamic"]);
    expect(await runWith(path, ["library"], { execPrograms: new Map([["/usr/lib/unprototyped.so", library]]) }))
      .toEqual({ exitCode: 0, stdout: "none_int\none_int arg\nlib_none\nlib_none\n" });
  }, 120_000);

  // What other systems leave as garbage stays a visible failure here.
  test.each([
    ["too-few", SIGILL],
    ["wrong-type", SIGILL],
    ["wrong-second", SIGILL],
    ["void-result", SIGILL],
    ["null", SIGILL],
    ["bad-address", SIGSEGV],
    ["prototyped", SIGILL],
  ] as const)("still trap for %s", async (mode, signal) => {
    expect(await run(program(arch, "-O2").path, mode))
      .toEqual({ exitCode: signalExitStatus(signal), stdout: "before\n" });
  }, 120_000);
});

it("keep the precise fork analysis", () => {
  expect(program("32", "-O2").instrumenter).not.toContain("compiler facts not used");
}, 120_000);

// GLib's casts name a type with a prototype, so a project like it asks for
// the same rules with a flag (docs/sdk-workarounds.md, `extra-arguments`).
describe.each([["32"], ["64"]] as const)("wasm%s calls with -fkandelo-drop-extra-arguments", (arch) => {
  const test = arch === "64" && !hasSysroot64 ? it.skip : it;
  const build = (name: string, ...flags: string[]) => {
    const path = join(dir, `${name}${arch}.wasm`);
    const built = spawnSync(join(repoRoot, "sdk/bin", sdkTool(`wasm${arch}`, "cc")),
      ["-O2", ...flags, join(repoRoot, "host/test/fixtures/extra-arguments.c"), "-o", path], { cwd: repoRoot, encoding: "utf8" });
    expect(built.status, built.stderr).toBe(0);
    return { path, warnings: built.stderr.match(/traps on WebAssembly/g)?.length ?? 0 };
  };

  test("drop the arguments the function does not take", async () => {
    const { path, warnings } = build("extra", "-fkandelo-drop-extra-arguments");
    // Only the casts whose call can still trap: another result or argument type.
    expect(warnings).toBe(2);
    const stdout = "both a user\nboth b user\ndestroy a\ndestroy b\ncompare 0\nclass_init\nscale 4.5\n";
    expect(await run(path)).toEqual({ exitCode: 0, stdout });
    expect(await run(path, "wrong")).toEqual({ exitCode: signalExitStatus(SIGILL), stdout });
  }, 120_000);

  test("still trap without the flag", async () => {
    const { path, warnings } = build("strict");
    expect(warnings).toBe(5);
    expect(await run(path)).toEqual({ exitCode: signalExitStatus(SIGILL), stdout: "both a user\nboth b user\n" });
  }, 120_000);
});

it("cost nothing where no call lacks a prototype", () => {
  const source = join(dir, "prototyped.c");
  writeFileSync(source, "int f(int (*g)(int), int (*h)()) { return g(1) + h(); }\n");
  const object = join(dir, "prototyped.o");
  execFileSync(join(repoRoot, "sdk/bin/wasm32-kandelo-cc"), ["-std=gnu17", "-O2", "-c", source, "-o", object], { stdio: "pipe" });
  const code = execFileSync("llvm-objdump", ["-d", object], { encoding: "utf8" });
  // h() passes nothing and uses the result, so there is nothing to adjust.
  expect(code.match(/call_indirect/g)).toHaveLength(2);
  expect(code).not.toContain("ref.test");
}, 60_000);

// Every program links these libc objects, so a test here would be a cost for
// all of them (scripts/build-musl.sh edits exit.c for this).
it("cost nothing in a program's startup and exit code", () => {
  const source = join(dir, "empty.c");
  writeFileSync(source, "int main(void) { return 0; }\n");
  for (const cc of ["wasm32-kandelo-cc", "wasm64-kandelo-cc"]) {
    const program = join(dir, `${cc}.wasm`);
    execFileSync(join(repoRoot, "sdk/bin", cc), ["-O2", source, "-o", program], { stdio: "pipe" });
    const code = execFileSync("llvm-objdump", ["-d", program], { encoding: "utf8" });
    expect(code).toContain("call_indirect");
    expect(code).not.toContain("ref.test");
  }
}, 120_000);
