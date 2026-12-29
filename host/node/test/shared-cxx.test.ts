/**
 * A C++ program linked against a C++ library: one runtime per process.
 *
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "../../test/centralized-test-helper";
import { resolvePackagePrefix } from "../../test/package-prefix";
import { SharedLibraryMachine } from "../../test/support/shared-library-machine";

const root = join(__dirname, "../../..");
const ready = existsSync(join(root, "sysroot/lib/libc.a")) && tryResolveBinary("kernel.wasm") !== null;

describe.skipIf(!ready)("C++ programs linked against shared libraries", () => {
  const out = makeHostScratchTempRoot("shared-cxx-");
  let machine: SharedLibraryMachine;
  beforeAll(() => {
    execFileSync("bash", [
      join(__dirname, "../../test/fixtures/shared-cxx/build.sh"), out, resolvePackagePrefix("libcxx"),
    ], { cwd: root, stdio: "pipe" });
  }, 1_800_000);
  afterEach(() => machine.destroy());

  it("share exceptions, types and virtual calls, in threads and fork children too", { timeout: 60_000 }, async () => {
    machine = await SharedLibraryMachine.boot({
      "/bin/main": join(out, "main.wasm"), "/usr/lib/libshape.so.1": join(out, "libshape.so.1"),
    });
    expect(await machine.run("/bin/main")).toEqual({ exitCode: 0, stdout: "library ready\npassed\n", stderr: "" });
    expect(machine.diagnostics).toEqual([]);
  });
});
