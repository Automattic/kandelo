/**
 * libc.so (packages/registry/libc-shared), which gives a library that a program
 * loads the libc functions the program does not contain.
 *
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { resolveBinary } from "../src/shared/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { SharedLibraryComputer } from "./support/shared-library-computer";

const root = resolve(__dirname, "../..");
const fixtures = join(__dirname, "fixtures/libc-shared");
const libcPath = "/usr/lib/libc.musl-wasm32.so.1";
const directory = makeHostScratchTempRoot("libc-shared-");

function build(name: string, source: string, ...flags: string[]): string {
  const linked = join(directory, `${name}.linked`), output = join(directory, name);
  execFileSync(join(root, "sdk/bin/wasm32-kandelo-cc"),
    ["-O2", join(fixtures, source), ...flags, "-o", linked], { stdio: "pipe" });
  execFileSync("bash", [join(root, "scripts/run-wasm-fork-instrument.sh"), linked, "-o", output],
    { cwd: root, stdio: "pipe" });
  return output;
}

describe("a library that needs libc functions the program lacks", () => {
  let libc: Uint8Array;
  let files: Record<string, string>;
  let computer: SharedLibraryComputer | undefined;

  beforeAll(() => {
    // The check in CI has built it alone (scripts/ci-pr-check.sh).
    const built = process.env.KANDELO_TEST_LIBC_SHARED ?? resolveBinary(`programs/wasm32/${execFileSync("cargo", [
      "xtask", "build-deps", "--arch", "wasm32", "output-path", "libc-shared", "libc-shared.so",
    ], { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim()}`);
    libc = new Uint8Array(readFileSync(built));
    files = {
      "/usr/bin/host": build("host", "host.c"),
      "/usr/bin/host-threads": build("host-threads", "host.c", "-DTHREADS"),
      "/usr/bin/host-pthread": build("host-pthread", "host.c", "-pthread"),
      "/usr/bin/host-ldl": build("host-ldl", "host.c", "-ldl"),
      // Linked against a library that opens others, and without -pthread or -ldl.
      "/usr/lib/libopener.so": build("libopener.so", "opener.c", "-shared", "-fPIC"),
      "/usr/bin/host-opener": build("host-opener", "host.c", "-DOPENER", `-L${directory}`, "-lopener"),
      "/usr/bin/host-forks": build("host-forks", "host.c", "-DFORKS"),
      "/usr/lib/library.so": build("library.so", "library.c", "-shared", "-fPIC"),
      "/usr/lib/memory.so": build("memory.so", "memory.c", "-shared", "-fPIC"),
      "/usr/lib/library-forks.so": build("library-forks.so", "library.c", "-DFORKS", "-shared", "-fPIC"),
      "/usr/lib/library-threads.so": build("library-threads.so", "library.c", "-DTHREADS", "-shared", "-fPIC"),
    };
  }, 120_000);
  afterEach(() => computer?.destroy());

  const output = (extra = "") => "123 1.25 No such file or directory\n1970-01-01 1 C 2.5\nfile\n" +
    `${extra}written at exit\natexit\n`;

  it("takes them from libc.so and shares the program's libc state", { timeout: 30_000 }, async () => {
    computer = await SharedLibraryComputer.boot({ ...files, [libcPath]: libc });
    expect(await computer.run("/usr/bin/host", ["host", "/usr/lib/library.so"])).toEqual({
      exitCode: 0, stdout: output(), stderr: "symbol not found: no_such_function\n",
    });
    expect(await computer.run("/usr/bin/host-threads", ["host", "/usr/lib/library-threads.so"])).toEqual({
      exitCode: 0, stdout: output("thread 5 7\n"), stderr: "symbol not found: no_such_function\n",
    });
  });

  it("gives all of its memory from one allocator, also if nobody frees any", { timeout: 30_000 }, async () => {
    computer = await SharedLibraryComputer.boot({ ...files, [libcPath]: libc });
    for (const program of ["host", "host-ldl"])
      expect(await computer.run(`/usr/bin/${program}`, ["host", "/usr/lib/memory.so"]), program).toEqual({
        exitCode: 0, stdout: "", stderr: "symbol not found: no_such_function\n",
      });
  });

  it("can start threads in a program linked with -pthread, -ldl or a library that opens libraries", { timeout: 30_000 }, async () => {
    computer = await SharedLibraryComputer.boot({ ...files, [libcPath]: libc });
    for (const program of ["host-pthread", "host-ldl", "host-opener"])
      expect(await computer.run(`/usr/bin/${program}`, ["host", "/usr/lib/library-threads.so"]), program).toEqual({
        exitCode: 0, stdout: output("thread 5 7\n"), stderr: "symbol not found: no_such_function\n",
      });
    expect(await computer.run("/usr/bin/host", ["host", "/usr/lib/library-threads.so"])).toMatchObject({
      exitCode: 1, stdout: "", stderr: expect.stringContaining("pthread_create"),
    });
  });

  it("can fork in every way in a program that forks or is linked with -ldl", { timeout: 30_000 }, async () => {
    computer = await SharedLibraryComputer.boot({ ...files, [libcPath]: libc });
    for (const program of ["host-forks", "host-ldl"])
      expect(await computer.run(`/usr/bin/${program}`, ["host", "/usr/lib/library-forks.so"]), program).toEqual({
        exitCode: 0, stdout: output("forked\n"), stderr: "symbol not found: no_such_function\n",
      });
    // Elsewhere the library loads too, and its vfork() fails.
    expect(await computer.run("/usr/bin/host", ["host", "/usr/lib/library-forks.so"])).toMatchObject({
      exitCode: 1, stderr: "wrong result\n",
    });
  });

  it("fails to load where libc.so is missing or belongs to another libc", { timeout: 30_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    expect(await computer.run("/usr/bin/host", ["host", "/usr/lib/library.so"])).toMatchObject({
      exitCode: 1, stdout: "", stderr: expect.stringContaining("unresolved side module binding"),
    });
    await computer.destroy();

    const other = Buffer.from(libc);
    const prefix = Buffer.from("__kandelo_libc_");
    for (let at = other.indexOf(prefix); at >= 0; at = other.indexOf(prefix, at + 1))
      if (/^[0-9a-f]{16}$/.test(other.toString("latin1", at + 15, at + 31))) other.write("0".repeat(16), at + 15);
    computer = await SharedLibraryComputer.boot({ ...files, [libcPath]: new Uint8Array(other) });
    expect(await computer.run("/usr/bin/host", ["host", "/usr/lib/library.so"])).toMatchObject({
      exitCode: 1, stdout: "", stderr: `the program was built with another libc than ${libcPath}\n`,
    });
  });
});
