/**
 * Libraries programs open with dlopen, compiled once per file and shared.
 *
 * WHY TypeScript: the tests drive the Node host's own API and class.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { bindProgramFacts } from "../src/program/program-facts";
import { plainProgramFacts } from "./support/program-facts";
import { LOADER_IMPORT, LOADER_MODULE } from "../src/generated/program-extensions";
import {
  installLibraryImages, libraryImageByTemplateId, libraryImageByVersion, type LibraryImage,
} from "../src/program/library-image";
import { SharedLibraries } from "../src/kernel/shared-libraries";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { SharedLibraryComputer } from "./support/shared-library-computer";
import { readLibraryFile } from "./support/wasm-reader";

const root = join(__dirname, "../..");
const ready = existsSync(join(root, "sysroot/lib/libc.a")) && tryResolveBinary("kernel.wasm") !== null;
const PASSED = { exitCode: 0, stderr: "", stdout: "program=1 thread=1 child=1 parent=1\n" };

describe.skipIf(!ready)("libraries opened by several programs", () => {
  const out = makeHostScratchTempRoot("loaded-libraries-");
  let computer: SharedLibraryComputer;
  const files = {
    "/bin/opener": join(out, "opener.wasm"),
    "/bin/blocks": join(out, "blocks.wasm"),
    "/usr/lib/libcounter.so": join(out, "libcounter.so"),
    "/usr/lib/libuser.so": join(out, "libuser.so"),
  };
  /** Both libraries were checked and new programs receive them. */
  const shared = () => vi.waitFor(async () => expect((await computer.libraries()).live).toBe(2), 10_000);

  beforeAll(() => {
    execFileSync("bash", [join(__dirname, "fixtures/loaded-libraries/build.sh"), out], { cwd: root, stdio: "pipe" });
  }, 300_000);
  afterEach(() => computer.destroy());

  it("compiles each library once", { timeout: 60_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    expect(await computer.run("/bin/opener")).toEqual(PASSED);
    await shared();
    for (let run = 0; run < 3; run++) expect(await computer.run("/bin/opener")).toEqual(PASSED);
    expect(await computer.libraries()).toEqual({ compiles: 2, live: 2 });
    expect(computer.diagnostics).toEqual([]);
  });

  it("gives them to a thread that started before the program opened them", { timeout: 60_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    for (let run = 0; run < 2; run++) {
      expect(await computer.run("/bin/opener", ["opener", "early"])).toEqual(PASSED);
      await shared();
    }
    expect(computer.diagnostics).toEqual([]);
  });

  it("frees each thread's variables of a library when the thread ends", { timeout: 60_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    expect(await computer.run("/bin/blocks")).toEqual(
      { exitCode: 0, stderr: "", stdout: "pthread=1 clone=1 child=1 main=1\n" });
    expect(computer.diagnostics).toEqual([]);
  });

  it("compiles a replaced library again", { timeout: 60_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    expect(await computer.run("/bin/opener")).toEqual(PASSED);
    await shared();
    await computer.host.writeFileToVfs(
      "/usr/lib/libcounter.so", new Uint8Array(readFileSync(join(out, "libcounter.so"))), 0o755);
    expect(await computer.run("/bin/opener")).toEqual(PASSED);
    expect((await computer.libraries()).compiles).toBe(3);
  });

  it("does not share a file that only its owner may read", { timeout: 60_000 }, async () => {
    computer = await SharedLibraryComputer.boot(files);
    for (const name of ["libcounter.so", "libuser.so"]) {
      await computer.host.writeFileToVfs(`/usr/lib/${name}`, new Uint8Array(readFileSync(join(out, name))), 0o700);
    }
    for (let run = 0; run < 2; run++) expect(await computer.run("/bin/opener")).toEqual(PASSED);
    expect(await computer.libraries()).toEqual({ compiles: 0, live: 0 });
  });

  it("leaves no copy behind when a library gets retirement checks", async () => {
    const text = (value: string) => [value.length, ...new TextEncoder().encode(value)];
    const section = (id: number, body: number[]) => [id, body.length, ...body];
    const wasm = (...sections: number[][]) => Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...sections.flat());
    const library = new Uint8Array(readFileSync(join(out, "libcounter.so")));
    const program = wasm(
      section(1, [1, 0x60, 0, 0]),
      section(2, [1, ...text(LOADER_MODULE), ...text(LOADER_IMPORT), 0, 0]),
    );
    const buffers: ArrayBuffer[] = [];
    const libraries = new SharedLibraries({
      version: async (path) => path === "/usr/lib/libcounter.so" ? 7 : 0,
      read: async () => library.slice(),
      admitTranslation: async () => undefined,
    }, readLibraryFile, async (copy) => {
      const checked = copy.slice(0);
      buffers.push(copy, checked);
      return checked;
    });
    const module = new WebAssembly.Module(program);
    bindProgramFacts(module, plainProgramFacts(module, { loadsLibraries: true }));
    await libraries.prepare(module, false, async () => [{ path: "/usr/lib/libcounter.so", version: 7 }]);
    expect(libraries.stats()).toEqual({ compiles: 1, live: 1 });
    expect(buffers.map((buffer) => buffer.detached)).toEqual([true, true]);
  });
});

describe("a report of a compiled library", () => {
  const bytes = Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0);
  const image = (content = bytes): LibraryImage => ({
    version: 7,
    module: new WebAssembly.Module(content),
    bytes: new SharedArrayBuffer(content.byteLength),
    encodedFacts: new SharedArrayBuffer(0),
    ptrWidth: 4,
    loaderMetadata: undefined,
    templateId: new Uint8Array(createHash("sha256").update(content).digest()),
  });

  it("is gone from a Worker that runs the next process", () => {
    const held = image();
    installLibraryImages([held]);
    expect(libraryImageByVersion(7)).toBe(held);
    installLibraryImages([]);
    expect([libraryImageByVersion(7), libraryImageByTemplateId(held.templateId)]).toEqual([undefined, undefined]);
  });

  const libraries = (versions: number[], content: Uint8Array | null = bytes) => new SharedLibraries({
    version: async () => versions.shift()!,
    read: async () => content && new Uint8Array(content),
    admitTranslation: async () => undefined,
  }, readLibraryFile);

  it("keeps a library too large for the retention window as long as its program", async () => {
    setFlagsFromString("--expose-gc");
    const collect = runInNewContext("gc") as () => void;
    const content = new Uint8Array(129 * 1024 * 1024);
    const templateId = new Uint8Array(createHash("sha256").update(content).digest());
    const known = libraries([7, 7], content);
    const programs = [new WebAssembly.Module(bytes)];
    const report = () => known.report(
      "/usr/lib/lib.so", { ...image(), bytes: new SharedArrayBuffer(content.byteLength), templateId }, programs[0]);
    await report();
    const settle = async () => {
      for (let round = 0; round < 5; round++) {
        await new Promise((resolve) => setTimeout(resolve, 10));
        collect();
      }
    };
    await settle();
    expect(known.stats().live).toBe(1);
    programs.pop();
    await settle();
    expect(known.stats().live).toBe(0);
  });

  it("is accepted when the file has that content", async () => {
    const known = libraries([7, 7]);
    await known.report("/usr/lib/lib.so", image());
    expect(known.stats()).toEqual({ compiles: 1, live: 1 });
  });

  it.each([
    ["names another version", [8], bytes],
    ["names a file without a version", [0], bytes],
    ["names a file that changed during the check", [7, 8], bytes],
    ["names a missing file", [7, 7], null],
    ["was compiled from other bytes", [7, 7], Uint8Array.of(...bytes, 0, 2, 1, 0x61)],
  ])("is ignored when it %s", async (_case, versions, content) => {
    const known = libraries(versions, content);
    await known.report("/usr/lib/lib.so", image());
    expect(known.stats()).toEqual({ compiles: 1, live: 0 });
  });
});
