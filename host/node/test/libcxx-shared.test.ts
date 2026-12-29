/**
 * libc++.so (packages/registry/libcxx-shared), which gives the C++ runtime to a
 * library that a C program loads.
 *
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "../../test/centralized-test-helper";
import { resolvePackagePrefix } from "../../test/package-prefix";
import { SharedLibraryMachine } from "../../test/support/shared-library-machine";

const root = resolve(__dirname, "../../..");
const fixtures = join(__dirname, "../../test/fixtures/libcxx-shared");
const libcxxPath = "/usr/lib/libc++.so.1";
const directory = makeHostScratchTempRoot("libcxx-shared-");

function output(name: string, file: string): Uint8Array {
  const path = execFileSync("cargo", [
    "xtask", "build-deps", "--arch", "wasm32", "output-path", name, file,
  ], { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  return new Uint8Array(readFileSync(resolveBinary(`programs/wasm32/${path}`)));
}

function build(name: string, source: string, ...flags: string[]): string {
  const linked = join(directory, `${name}.linked`), built = join(directory, name);
  let compiler = "wasm32posix-cc";
  if (source.endsWith(".cpp")) {
    const libcxx = resolvePackagePrefix("libcxx");
    compiler = "wasm32posix-c++";
    flags.push("-nostdinc++", "-isystem", join(libcxx, "include/c++/v1"), `-L${join(libcxx, "lib")}`);
  }
  execFileSync(join(root, "sdk/bin", compiler),
    ["-O2", join(fixtures, source), ...flags, "-o", linked], { stdio: "pipe" });
  execFileSync("bash", [join(root, "scripts/run-wasm-fork-instrument.sh"), linked, "-o", built],
    { cwd: root, stdio: "pipe" });
  return built;
}

describe("a C++ library that a C program loads", () => {
  let files: Record<string, string | Uint8Array>;
  let runtime: Record<string, Uint8Array>;
  let machine: SharedLibraryMachine | undefined;

  beforeAll(() => {
    runtime = { [libcxxPath]: output("libcxx-shared", "libcxx-shared.so") };
    files = {
      "/usr/lib/libc.musl-wasm32.so.1": output("libc-shared", "libc-shared.so"),
      "/usr/bin/host": build("host", "host.c"),
      "/usr/bin/host-ldl": build("host-ldl", "host.c", "-ldl"),
      "/usr/bin/host-cxx": build("host-cxx", "host.cpp"),
      "/usr/bin/host-rdynamic": build("host-rdynamic", "host.cpp", "-rdynamic"),
      "/usr/lib/library.so": build("library.so", "library.cpp", "-shared", "-fPIC"),
      "/usr/lib/library-threads.so": build("library-threads.so", "library.cpp", "-DTHREADS", "-shared", "-fPIC"),
      "/usr/lib/catcher.so": build("catcher.so", "catcher.cpp", "-shared", "-fPIC"),
    };
  }, 120_000);
  afterEach(() => machine?.destroy());

  it("takes the C++ runtime from libc++.so", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot({ ...files, ...runtime });
    expect(await machine.run("/usr/bin/host", ["host", "/usr/lib/library.so"])).toEqual({
      exitCode: 0, stdout: "constructed\n42 1.25 St12out_of_range\ndestroyed\n", stderr: "",
    });
  });

  it("shares it with the other libraries", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot({ ...files, ...runtime });
    expect(await machine.run("/usr/bin/host", ["host", "/usr/lib/catcher.so"])).toEqual({
      exitCode: 0, stdout: "constructed\ncaught: thrown by a library\ndestroyed\n", stderr: "",
    });
  });

  it("works in a C++ program that keeps its own runtime to itself", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot({ ...files, ...runtime });
    expect(await machine.run("/usr/bin/host-cxx", ["host", "/usr/lib/library.so"])).toEqual({
      exitCode: 0, stdout: "constructed\n42 1.25 St12out_of_range\nthrown by the program\ndestroyed\n", stderr: "",
    });
  });

  it("stays out of a program that offers a part of its own runtime", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot({ ...files, ...runtime });
    expect(await machine.run("/usr/bin/host-rdynamic", ["host", "/usr/lib/library.so"])).toMatchObject({
      exitCode: 1, stderr: expect.stringContaining("unresolved side module binding"),
    });
  });

  it("can start threads in a program linked with -ldl", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot({ ...files, ...runtime });
    expect(await machine.run("/usr/bin/host-ldl", ["host", "/usr/lib/library-threads.so"])).toEqual({
      exitCode: 0, stdout: "constructed\n42 1.25 St12out_of_range thread 1 5\ndestroyed\n", stderr: "",
    });
  });

  it("fails to load where libc++.so is missing", { timeout: 30_000 }, async () => {
    machine = await SharedLibraryMachine.boot(files);
    expect(await machine.run("/usr/bin/host", ["host", "/usr/lib/library.so"])).toMatchObject({
      exitCode: 1, stdout: "", stderr: expect.stringContaining("unresolved side module binding"),
    });
  });
});
