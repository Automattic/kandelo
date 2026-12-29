/**
 * Link-time optimization (-flto, -flto=thin), for programs that fork too.
 *
 * The linker then generates the code, after inlining calls across source
 * files, so the SDK has it write the compiler facts that fork
 * instrumentation reads (docs/sdk-guide.md, "Link-time optimization"). The
 * program in fixtures/sdk-lto forks several calls deep across its files, and
 * parent and child both check every frame on their way back to main.
 */
import { afterAll, describe, expect, it } from "vitest";
import { execFile } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { inflateSync } from "node:zlib";
import { makeHostScratchTempRoot, runCentralizedProgram } from "../../test/centralized-test-helper";
import { stampFixtureAbiContract } from "../../test/support/stamp-abi-contract";
import { tryResolveBinary } from "../src/binary-resolver";
import { NodePlatformIO } from "../src/vfs/host-directories";

const run = promisify(execFile);
const root = fileURLToPath(new URL("../../../", import.meta.url));
const fixtures = fileURLToPath(new URL("../../test/fixtures/sdk-lto/", import.meta.url));
const sources = ["main.c", "walk.c", "visit.c"].map((name) => join(fixtures, name));
const [main, walk, visit] = sources as [string, string, string];
const scratch = makeHostScratchTempRoot("sdk-lto-");
afterAll(() => rmSync(scratch, { recursive: true, force: true }));

const TIMEOUT = 120_000;

async function sdk(tool: string, ...args: string[]) {
  const { stderr } = await run(join(root, "sdk/bin", `wasm32posix-${tool}`), args, { cwd: scratch });
  return stderr;
}

function isBitcode(path: string): boolean {
  return readFileSync(path).subarray(0, 4).equals(Buffer.from([0x42, 0x43, 0xc0, 0xde]));
}

/** The decoded text of a module's compiler facts. */
function facts(path: string): string {
  const module = new WebAssembly.Module(readFileSync(path));
  const section = Buffer.concat(
    WebAssembly.Module.customSections(module, "kandelo.calltypes").map((bytes) => Buffer.from(bytes)),
  );
  const magic = Buffer.from("KCTZ\0\0\0\x01", "binary");
  let text = "";
  for (let at = 0; at < section.length; ) {
    if (section.subarray(at, at + 8).equals(magic)) {
      const end = at + 24 + Number(section.readBigUInt64LE(at + 16));
      text += inflateSync(section.subarray(at + 24, end)).toString();
      at = end;
    } else {
      const next = section.indexOf(magic, at);
      const end = next < 0 ? section.length : next;
      text += section.subarray(at, end).toString();
      at = end;
    }
  }
  return text;
}

/** Instrument a linked program for fork, from compiler facts. */
async function instrument(linked: string, ...args: string[]): Promise<string> {
  const tool = join(root, "scripts/run-wasm-fork-instrument.sh");
  const report = await run("bash", [tool, linked, "--sink-report", ...args], { cwd: root });
  expect(report.stdout.split("\n")[0], report.stdout).toBe("source\tfacts");
  const output = `${linked}.instrumented.wasm`;
  await run("bash", [tool, linked, "-o", output, ...args], { cwd: root });
  stampFixtureAbiContract(output);
  return output;
}

async function passes(programPath: string, ...argv: string[]) {
  const result = await runCentralizedProgram({
    programPath,
    argv: ["sdk-lto", ...argv],
    timeout: 30_000,
    io: new NodePlatformIO(),
    useDefaultRootfs: false,
  });
  expect(result.exitCode, JSON.stringify(result)).toBe(0);
  expect(result.stdout).toContain("PASS sdk-lto");
}

describe("link-time optimization", () => {
  it.each([
    ["-O2", "-flto=thin"],
    ["-O2", "-flto"],
    ["-O0", "-flto=thin"],
    ["-O0", "-flto=full"],
  ])("a program built with %s %s forks deep in calls across files", async (level, lto) => {
    const linked = join(scratch, `program${level}${lto}.wasm`);
    await sdk("cc", level, lto, ...sources, "-o", linked);
    await passes(await instrument(linked));
  }, TIMEOUT);

  it("links bitcode with ordinary objects and archives, with or without -flto", async () => {
    const directory = join(scratch, "mixed");
    mkdirSync(directory);
    const object = (name: string) => join(directory, `${name}.o`);
    const archive = join(directory, "libwalk.a");
    // -ffat-lto-objects is accepted for the packages that pass it.
    const warnings = await sdk("cc", "-O2", "-flto", "-ffat-lto-objects", "-c", visit, "-o", object("visit"));
    expect(warnings).toContain("-ffat-lto-objects is ignored");
    await Promise.all([
      sdk("cc", "-O2", "-c", main, "-o", object("main")),
      sdk("cc", "-O2", "-flto=thin", "-c", walk, "-o", object("walk")),
    ]);
    expect(["main", "walk", "visit"].map((name) => isBitcode(object(name)))).toEqual([false, true, true]);
    await sdk("ar", "rcs", archive, object("walk"));
    const linked = join(directory, "program.wasm");
    await sdk("cc", object("main"), object("visit"), archive, "-o", linked);
    await passes(await instrument(linked));
  }, TIMEOUT);

  it.each(["-fno-lto", "-flto"])("makes one ordinary object with -r and %s", async (lto) => {
    const directory = join(scratch, `relocatable${lto}`);
    mkdirSync(directory);
    const part = join(directory, "part.o");
    await sdk("cc", "-O2", lto, "-r", walk, visit, "-o", part);
    expect(isBitcode(part)).toBe(false);
    expect(facts(part)).toMatch(/^F\twalk\t/m);
    const linked = join(directory, "program.wasm");
    await sdk("cc", "-O2", main, part, "-o", linked);
    await passes(await instrument(linked));
  }, TIMEOUT);

  it.each(["-flto=thin", "-flto"])("builds a shared library that forks with %s", async (lto) => {
    const library = join(scratch, `library${lto}.so`);
    await sdk("cc", "-shared", "-fPIC", "-O2", lto, `-I${join(root, "libc/glue")}`,
      join(fixtures, "library.c"), walk, visit, "-o", library);
    const linked = join(scratch, `loader${lto}.wasm`);
    // A library's longjmp comes from the program, which -rdynamic alone does
    // not export, with or without -flto.
    await sdk("cc", "-O2", lto, "-DSDK_LTO_DLOPEN", main, "-ldl", "-rdynamic",
      "-Wl,--export=__wasm_longjmp", "-o", linked);
    const side = await instrumentLibrary(library);
    await passes(await instrument(linked, "--side-modules", "assume-all-entries-fork-returning"), side);
  }, TIMEOUT);

  it("describes each function once, however many files inline it", async () => {
    // Every file calls into all the others, so ThinLTO copies every file's
    // functions into every other module it optimizes.
    const count = 12;
    const directory = join(scratch, "many");
    mkdirSync(directory);
    const names = Array.from({ length: count }, (_, i) => i);
    const files = names.map((i) => {
      const file = join(directory, `unit${i}.c`);
      writeFileSync(file, [
        ...names.map((j) => `int small${j}(int);`),
        `static int hidden(int x) { return x * ${i + 2}; }`,
        `int (*volatile pointer${i})(int) = hidden;`,
        `int small${i}(int x) { return pointer${i}(x) + hidden(x) + ${i}; }`,
        `int all${i}(int x) { ${names.map((j) => `x += small${j}(x);`).join(" ")} return x; }`,
        // An unforked program would drop the facts.
        i === 0 ? `int fork(void); ${names.slice(1).map((j) => `int all${j}(int);`).join(" ")}
          int main(int argc, char **argv) { return (fork() + ${names.map((j) => `all${j}(argc)`).join(" + ")}) & 1; }` : "",
      ].join("\n"));
      return file;
    });
    const [plain, thin, full] = await Promise.all(["-fno-lto", "-flto=thin", "-flto"].map(async (lto) => {
      const linked = join(directory, `many${lto}.wasm`);
      await sdk("cc", "-O2", lto, ...files, "-o", linked);
      return facts(linked);
    })) as [string, string, string];
    for (const text of [thin, full]) {
      expect(text.length).toBeLessThan(plain.length * 1.1);
      // The lines about the source are the same as an ordinary build's.
      const source = (all: string) => all.split("\n").filter((line) => /^(Q|W|Z|SL|SE|SC|SA|JS|JL)\t/.test(line)).sort();
      expect(source(text)).toEqual(source(plain));
      const defined = text.split("\n").flatMap((line) => /^F\t((?:small|all)\d+)\t/.exec(line)?.[1] ?? []);
      expect(defined).toEqual([...new Set(defined)]);
      expect(text).toMatch(/^F\t(__main_argc_argv|main)\t/m);
    }
  }, TIMEOUT);
});

/** Instrument a side module whose entries can reach fork. */
async function instrumentLibrary(library: string): Promise<string> {
  const output = `${library}.instrumented.so`;
  await run("bash", [join(root, "scripts/run-wasm-fork-instrument.sh"), library, "-o", output, "--entry", "env.fork"], { cwd: root });
  stampFixtureAbiContract(output);
  return output;
}

// Built by scripts/build-programs.sh from C++ (programs/lto_*.cpp).
describe.each(["lto_setjmp_throw", "lto_full_setjmp_throw"])("%s", (name) => {
  it("returns from longjmp and catches a C++ exception", async () => {
    const program = tryResolveBinary(`programs/${name}.wasm`);
    expect(program && existsSync(program), "scripts/build-programs.sh did not produce it").toBe(true);
    const result = await runCentralizedProgram({
      programPath: program!, argv: [name], useDefaultRootfs: false, timeout: 30_000,
    });
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain("PASS lto_setjmp_throw");
  }, 60_000);
});
