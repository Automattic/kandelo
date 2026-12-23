import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { SIGILL, signalExitStatus } from "../src/trap-signals";
import { runCentralizedProgram } from "./centralized-test-helper";

// GLib calls `(GFunc) g_free` with two arguments. --kandelo-callback-casts
// makes the calls in a file pass only the arguments the function takes
// (docs/sdk-workarounds.md, `callback-casts`).
const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const fixture = join(repoRoot, "host/test/fixtures/callback-casts.c");
const forkInstrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");
const hasSysroot64 = existsSync(join(repoRoot, "sysroot64/lib/libc.a"));
const FLAG = "--kandelo-callback-casts";

let dir: string;
beforeAll(() => { dir = mkdtempSync(join(tmpdir(), "kandelo-callback-casts-")); });
afterAll(() => { rmSync(dir, { recursive: true, force: true }); });

const programs = new Map<string, string>();
function program(arch: "32" | "64", opt: string, flags: string[]) {
  const key = ["casts", arch, opt, ...flags].join("");
  let path = programs.get(key);
  if (!path) {
    const raw = join(dir, `${key}.raw.wasm`);
    path = join(dir, `${key}.wasm`);
    execFileSync(join(repoRoot, `sdk/bin/wasm${arch}posix-cc`),
      [opt, "-Wno-cast-function-type-mismatch", ...flags, fixture, "-o", raw], { cwd: repoRoot, stdio: "pipe" });
    execFileSync(forkInstrument, [raw, "-o", path], { cwd: repoRoot, stdio: "pipe" });
    programs.set(key, path);
  }
  return path;
}

async function run(path: string, mode: string) {
  const { exitCode, stdout } = await runCentralizedProgram({
    programPath: path, argv: ["casts", mode], useDefaultRootfs: false, timeout: 20_000,
  });
  return { exitCode, stdout };
}

describe.each([["32"], ["64"]] as const)("wasm%s calls through prototyped pointers", (arch) => {
  const test = arch === "64" && !hasSysroot64 ? it.skip : it;

  test.each(["-O0", "-O2"])("drop extra arguments with the flag at %s", async (opt) => {
    expect(await run(program(arch, opt, [FLAG]), "accepted")).toEqual({
      exitCode: 0,
      stdout: "none\none a\ntwo a b\none_int a\none_int a\ncompare 0\n",
    });
  }, 120_000);

  test("can fork inside the called function", async () => {
    expect(await run(program(arch, "-O2", [FLAG]), "fork"))
      .toEqual({ exitCode: 0, stdout: "child a\nparent 9\nback\n" });
  }, 120_000);

  test.each(["too-few", "wrong-type", "void-result"])("still trap for %s", async (mode) => {
    expect(await run(program(arch, "-O2", [FLAG]), mode))
      .toEqual({ exitCode: signalExitStatus(SIGILL), stdout: "before\n" });
  }, 120_000);

  test("trap without the flag", async () => {
    expect(await run(program(arch, "-O2", []), "extra"))
      .toEqual({ exitCode: signalExitStatus(SIGILL), stdout: "before\n" });
  }, 120_000);
});

it("warns only about the casts that still trap", () => {
  const warnings = (flags: string[]) => {
    const { status, stderr } = spawnSync(join(repoRoot, "sdk/bin/wasm32posix-cc"),
      ["-c", ...flags, fixture, "-o", join(dir, "warnings.o")], { encoding: "utf8" });
    expect(status).toBe(0);
    return [...stderr.matchAll(/calling '(\w+)' through/g)].map((m) => m[1]);
  };
  expect(warnings([]).length).toBeGreaterThan(6);
  expect(warnings([FLAG])).toEqual(["two", "wide", "none"]);
}, 60_000);

it("refuses a compile that cannot apply it", () => {
  const { status, stderr } = spawnSync(join(repoRoot, "sdk/bin/wasm32posix-cc"),
    ["-c", "-flto", "-fsanitize=cfi", FLAG, fixture, "-o", join(dir, "cfi.o")], { encoding: "utf8" });
  expect(status).not.toBe(0);
  expect(stderr).toContain(FLAG);
}, 60_000);
