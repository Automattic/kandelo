/** WHY TypeScript: it compiles a fixture and boots a computer with the host's API. */
import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { makeHostScratchTempRoot } from "../../../../host/test/centralized-test-helper";
import { SharedLibraryComputer } from "../../../../host/test/support/shared-library-computer";

const ldd = tryResolveBinary("programs/posix-utils-lite/ldd.wasm");

describe.skipIf(!ldd)("posix-utils-lite ldd", () => {
  let computer: SharedLibraryComputer;
  const run = async (args: string[], env: string[] = []) => computer.run("/bin/ldd", ["ldd", ...args], env);

  beforeAll(async () => {
    const out = makeHostScratchTempRoot("ldd-");
    const compile = (name: string, source: string, ...args: string[]) => {
      writeFileSync(join(out, `${name}.c`), source);
      execFileSync("wasm32-kandelo-cc", [join(out, `${name}.c`), "-L", out, ...args], { stdio: "pipe" });
      return args[args.length - 1];
    };
    const library = (name: string, source: string, ...args: string[]) =>
      compile(name, source, "-shared", "-fPIC", ...args, `-Wl,-soname,lib${name}.so.1`, "-o", join(out, `lib${name}.so`));
    const base = library("base", "int base(void) { return 1; }");
    const top = library("top", "int base(void); int top(void) { return base(); }", "-lbase", "-Wl,-rpath,$ORIGIN/../deep");
    const main = "int top(void); int main(void) { return top(); }";
    computer = await SharedLibraryComputer.boot({
      "/bin/ldd": ldd!,
      "/opt/lib/libtop.so.1": top,
      "/opt/deep/libbase.so.1": base,
      "/other/libtop.so.1": top,
      "/bin/run-path": compile("run-path", main, "-ltop", "-Wl,-rpath,/none:/opt/lib", "-o", join(out, "run-path")),
      "/bin/plain": compile("plain", main, "-ltop", "-o", join(out, "plain")),
      "/bin/static": compile("static", "int main(void) { return 0; }", "-o", join(out, "static")),
      "/etc/text": new TextEncoder().encode("text\n"),
    });
  }, 120_000);
  afterAll(() => computer?.destroy());

  it("prints each library where the loader finds it", async () => {
    expect(await run(["/bin/run-path"])).toEqual({
      stdout: "\tlibtop.so.1 => /opt/lib/libtop.so.1\n\tlibbase.so.1 => /opt/lib/../deep/libbase.so.1\n",
      stderr: "", exitCode: 0,
    });
  });

  it("searches LD_LIBRARY_PATH and reports what is missing", async () => {
    expect(await run(["/bin/plain"])).toEqual({ stdout: "\tlibtop.so.1 => not found\n", stderr: "", exitCode: 1 });
    expect(await run(["/bin/plain"], ["LD_LIBRARY_PATH=/other"])).toEqual({
      stdout: "\tlibtop.so.1 => /other/libtop.so.1\n\tlibbase.so.1 => not found\n", stderr: "", exitCode: 1,
    });
  });

  it("reads a library, and several files at once", async () => {
    expect((await run(["/opt/lib/libtop.so.1", "/opt/deep/libbase.so.1"])).stdout).toBe(
      "/opt/lib/libtop.so.1:\n\tlibbase.so.1 => /opt/lib/../deep/libbase.so.1\n"
        + "/opt/deep/libbase.so.1:\n\tstatically linked\n",
    );
  });

  it("tells files that load no libraries", async () => {
    for (const file of ["/bin/static", "/etc/text"]) {
      expect(await run([file])).toEqual({ stdout: "", stderr: "\tnot a dynamic executable\n", exitCode: 1 });
    }
    expect((await run(["/nosuch"])).stderr).toBe("ldd: /nosuch: No such file or directory\n");
  });
});
