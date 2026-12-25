/**
 * Programs linked against shared libraries, on the Node host.
 *
 * The fixture (fixtures/shared-libraries) is two libraries and two programs.
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { SharedLibraryMachine } from "./support/shared-library-machine";

const root = join(__dirname, "../..");
const kernel = tryResolveBinary("kernel.wasm") !== null;

describe.each([["wasm32", "sysroot"], ["wasm64", "sysroot64"]])("%s programs linked against shared libraries", (arch, sysroot) => {
  const ready = kernel && existsSync(join(root, sysroot, "lib/libc.a"));
  const out = makeHostScratchTempRoot(`shared-libraries-${arch}-`);
  let machine: SharedLibraryMachine;
  const files = (libraries = "/usr/lib"): Record<string, string | Uint8Array> => ({
    ...Object.fromEntries(["program-a", "program-b", "program-b-runpath", "program-c"]
      .map((name) => [`/bin/${name}`, join(out, `${name}.wasm`)])),
    [`${libraries}/libbase.so.1`]: join(out, "libbase.so.1"),
    [`${libraries}/libtop.so.1`]: join(out, "libtop.so.1"),
  });
  const boot = async (contents = files()) => machine = await SharedLibraryMachine.boot(contents);
  const PROGRAM_B = "program-b : counter=5 calls=0 hook=-4 compute=30 events=base,top\n";
  const PROGRAM_B_OUTPUT = { exitCode: 0, stderr: "", stdout: `${PROGRAM_B}destroy top\ndestroy base\n` };

  beforeAll(() => {
    if (!ready) return;
    execFileSync("bash", [join(__dirname, "fixtures/shared-libraries/build.sh"), out], {
      cwd: root, stdio: "pipe", env: { ...process.env, KANDELO_FIXTURE_ARCH: arch },
    });
  }, 300_000);
  afterEach(() => machine.destroy());

  it.skipIf(!ready)("calls, shares data, starts threads, forks, execs and reopens them", { timeout: 60_000 }, async () => {
    await boot();
    const result = await machine.run("/bin/program-a");
    expect(result, JSON.stringify(result)).toMatchObject({ exitCode: 0, stderr: "" });
    expect(result.stdout).toContain("program-b from-a: counter=5 calls=0 hook=-4 compute=30 events=base,top\n");
    expect(result.stdout).toContain("program-a passed\ndestroy top\ndestroy base\n");
    expect(machine.diagnostics).toEqual([]);
    // Both programs, two fork children and three threads.
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("compiles each library once for programs that start together", { timeout: 60_000 }, async () => {
    await boot();
    const runs = await Promise.all([
      machine.run("/bin/program-b"), machine.run("/bin/program-a", ["program-a", "events"]), machine.run("/bin/program-b"),
    ]);
    expect(runs.map(({ exitCode }) => exitCode)).toEqual([0, 0, 0]);
    // Writable data is each process's own: program-b changes the counter.
    expect(await machine.run("/bin/program-b")).toEqual(PROGRAM_B_OUTPUT);
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("shares them with a program that uses dlopen, in either order", { timeout: 60_000 }, async () => {
    for (const programs of [["program-b", "program-c"], ["program-c", "program-b"]]) {
      await boot();
      for (const program of programs) {
        const result = await machine.run(`/bin/${program}`);
        expect(result.stdout, JSON.stringify(result))
          .toContain(program === "program-c" ? "program-c compute=40\n" : PROGRAM_B);
        await vi.waitFor(async () => expect((await machine.libraries()).live).toBe(2), 10_000);
      }
      expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
      if (programs[0] === "program-b") await machine.destroy();
    }
  });

  it.skipIf(!ready)("finds them through the program's run path and LD_LIBRARY_PATH", { timeout: 60_000 }, async () => {
    await boot(files("/opt/fixture/lib"));
    expect(await machine.run("/bin/program-b-runpath", ["program-b"])).toEqual(PROGRAM_B_OUTPUT);
    expect(await machine.run("/bin/program-b", ["program-b"], ["LD_LIBRARY_PATH=/none:/opt/fixture/lib"]))
      .toEqual(PROGRAM_B_OUTPUT);
    expect((await machine.run("/bin/program-b")).exitCode).toBe(127);
  });

  it.skipIf(!ready).each([
    ["a missing library", { "/usr/lib/libtop.so.1": undefined }, "library not found in the library search path: libtop.so.1"],
    ["a missing dependency of a library", { "/usr/lib/libbase.so.1": undefined },
      "library not found in the library search path: libbase.so.1"],
    ["a missing symbol", { "/usr/lib/libbase.so.1": "incompatible/libbase.so.1" }, "symbol not found: base_sum"],
    ["a file that is not a library", { "/usr/lib/libbase.so.1": new TextEncoder().encode("not wasm") },
      "/usr/lib/libbase.so.1"],
  ])("reports %s before main", { timeout: 60_000 }, async (_name, changes, message) => {
    const contents = Object.entries({ ...files(), ...changes as Record<string, string | Uint8Array | undefined> })
      .filter((entry): entry is [string, string | Uint8Array] => entry[1] !== undefined)
      .map(([path, source]) => [path, typeof source === "string" && !source.startsWith("/") ? join(out, source) : source]);
    await boot(Object.fromEntries(contents));
    const result = await machine.run("/bin/program-a");
    expect(result.exitCode, JSON.stringify(result)).toBe(127);
    expect(result.stdout).toBe("");
    expect(result.stderr).toMatch(/^\S*program-a: error while loading shared libraries: /);
    expect(result.stderr).toContain(message);
  });
});
