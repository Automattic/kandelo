import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

import { tryResolveBinary } from "../src/binary-resolver";
import { runGuestBuild } from "../src/node-guest-build";
import { guestBuildPlan } from "../../test/support/guest-build-plan";

// Each build system builds, natively inside Kandelo, a program and a plugin
// module the program loads with dlopen(3). The plugin calls back into the
// program and into libc, which the program exports. Each also builds a shared
// library and a program linked against it, which must run from the build tree
// and, through the run path the install gives it, once installed.
const here = dirname(fileURLToPath(import.meta.url));
const fixture = join(here, "../../test/fixtures/guest-build/plugins");
const kernelPath = tryResolveBinary("kernel.wasm");
const imagePath = tryResolveBinary("programs/kandelo-build-image.kandelo-disk");
const available = kernelPath !== null && imagePath !== null;

const pluginOutput = "plugin: host_scale=3\nplugin_run(7) = 22\n";

const workspaces: string[] = [];
afterEach(() => {
  for (const dir of workspaces.splice(0)) rmSync(dir, { recursive: true, force: true });
});

async function build(name: string, script: string[], logs: string[]) {
  const dir = mkdtempSync(join(tmpdir(), `kandelo-plugins-${name}-`));
  workspaces.push(dir);
  cpSync(fixture, dir, { recursive: true });
  let log = "";
  const { exitCode } = await runGuestBuild({
    kernelWasm: new Uint8Array(readFileSync(kernelPath!)),
    image: new Uint8Array(readFileSync(imagePath!)),
    plan: guestBuildPlan({
      workspace: dir,
      argv: ["/bin/sh", "-c", ["set -eu", ...script].join("\n")],
      sourceDateEpoch: 1704067200,
      timeoutMs: 1_500_000,
    }),
    log: (chunk) => { log += new TextDecoder().decode(chunk); },
  });
  const read = (file: string) => {
    try { return readFileSync(join(dir, file), "utf8"); } catch { return "(missing)"; }
  };
  const detail = `${log}\n` + logs
    .map((file) => `--- ${file}\n${read(file).slice(-4000)}`).join("\n");
  return { dir, exitCode, read, detail, exists: (file: string) => existsSync(join(dir, file)) };
}

describe.skipIf(!available)("Shared libraries and plugin modules built inside Kandelo (Node host, build image)", () => {
  it("Libtool", async () => {
    const r = await build("libtool", [
      "autoreconf -fi > autoreconf.log 2>&1",
      "./configure --prefix=$PWD/stage > configure.log 2>&1",
      "make > make.log 2>&1",
      "./host .libs/greet.so > run.out",
      "./use-counter",
      "make install > install.log 2>&1",
      "./stage/bin/use-counter",
      "ls stage/lib stage/lib/kandelo-plugins > installed.list",
    ], ["autoreconf.log", "configure.log", "make.log", "install.log"]);
    expect(r.exitCode, r.detail).toBe(0);

    const configureLog = r.read("configure.log");
    expect(configureLog).toMatch(/checking dynamic linker characteristics\.\.\. Kandelo libc/);
    expect(configureLog).toMatch(/checking whether to build shared libraries\.\.\. yes/);
    // libc provides dlopen, as on any Unix: the SDK links its loader into a
    // program that calls it, so the probe needs no -ldl.
    expect(configureLog).toMatch(/checking for library containing dlopen\.\.\. none required/);
    expect(r.read("run.out")).toBe(pluginOutput);
    expect(r.read("installed.list")).toMatch(/^libcounter\.so$/m);
    expect(r.read("installed.list")).toMatch(/^libcounter\.so\.1$/m);
    expect(r.read("installed.list")).toMatch(/^libcounter\.so\.1\.2\.1$/m);
    expect(r.read("installed.list")).toMatch(/^greet\.so$/m);
    expect(r.read("installed.list")).toMatch(/^greet\.la$/m);
  }, 1_800_000);

  it("CMake", async () => {
    const r = await build("cmake", [
      "cmake -S . -B build -DCMAKE_INSTALL_PREFIX=$PWD/stage > configure.log 2>&1",
      "cmake --build build > build.log 2>&1",
      "./build/host ./build/libgreet.so > run.out",
      "./build/use-counter",
      "cmake --install build > install.log 2>&1",
      "rm -r build",
      "./stage/bin/use-counter",
      "ls stage/lib > installed.list",
    ], ["configure.log", "build.log", "install.log"]);
    expect(r.exitCode, r.detail).toBe(0);
    expect(r.read("run.out")).toBe(pluginOutput);
    expect(r.read("installed.list")).toBe("libcounter.so\nlibcounter.so.1\nlibcounter.so.1.2.3\nlibgreet.so\n");
  }, 1_800_000);

  it("Meson", async () => {
    const r = await build("meson", [
      "meson setup build --prefix=$PWD/stage --libdir=lib > setup.log 2>&1",
      "ninja -C build > ninja.log 2>&1",
      "./build/host ./build/libgreet.so > run.out",
      "./build/use-counter",
      "meson install -C build > install.log 2>&1",
      "rm -r build",
      "./stage/bin/use-counter",
      "ls stage/lib > installed.list",
    ], ["setup.log", "ninja.log", "install.log"]);
    expect(r.exitCode, r.detail).toBe(0);
    expect(r.read("run.out")).toBe(pluginOutput);
    expect(r.read("installed.list")).toBe("libcounter.so\nlibcounter.so.1\nlibcounter.so.1.2.3\nlibgreet.so\n");
  }, 1_800_000);
});
