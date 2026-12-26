import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { tryResolveBinary } from "../src/binary-resolver";
import { FORK_CAP_DYLINK_MAIN, readForkInstrumentCapabilities } from "../src/dylink";
import { runCentralizedProgram } from "./centralized-test-helper";
import {
  buildNoForkDlopenFixture,
  NO_FORK_DLOPEN_FORKS,
  NO_FORK_DLOPEN_FORKS_RAW,
  NO_FORK_DLOPEN_INSTRUMENTED,
  NO_FORK_DLOPEN_PLAIN,
  NO_FORK_DLOPEN_REPLAY,
  type NoForkDlopenFixture,
} from "./no-fork-dlopen-fixture";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
// A process its host stops with a Wasm trap: 128 + SIGILL.
const SIGILL_STATUS = 132;
const hasPrerequisites =
  existsSync(join(repoRoot, "sysroot", "lib", "libc.a"))
  && tryResolveBinary("kernel.wasm") !== null;
// dlerror() carries the host's reason for the refusal (libc's set_refusal
// reads it back through KANDELO_LOADER_REASON); host/test/dylink.test.ts
// checks the same reason in the loader directly.
const refused = (library: string): string =>
  `refused: ${library}: this program cannot fork, so it cannot load a library that imports env.fork`;

// WHY: a program that can dlopen keeps the fork entry only when linked with
// -ldl. Without it, wasm-fork-instrument makes no function resumable and
// emits only the table barriers that reconcile each pthread Worker's table
// (docs/fork-instrumentation.md, "Fork sinks and compiler facts"). The hosts
// must then load instrumented and plain side modules, refuse any that import
// env.fork, and let every thread call into a module another thread mapped.
// Browser twin: apps/browser-demos/test/dlopen-no-fork-main.spec.ts.
describe.skipIf(!hasPrerequisites)("dlopen from a main program without fork", () => {
  let fixture: NoForkDlopenFixture;
  beforeAll(() => {
    fixture = buildNoForkDlopenFixture();
  }, 300_000);
  afterAll(() => fixture?.cleanup());

  it("links no fork entry and makes no main-program function resumable", () => {
    for (const [path, report, threaded] of [
      [fixture.programPath, fixture.sinkReports.program, false],
      [fixture.threadsPath, fixture.sinkReports.threads, true],
      [fixture.declaredPath, fixture.sinkReports.declared, false],
    ] as const) {
      const module = new WebAssembly.Module(new Uint8Array(readFileSync(path)) as unknown as BufferSource);
      const imports = WebAssembly.Module.imports(module).map((imp) => `${imp.module}.${imp.name}`);
      expect(imports, path).not.toContain("kernel.kernel_fork");
      expect(imports, path).toContain("kandelo.loader.v3.__kandelo_map_module_v3");
      expect(imports.includes("kernel.kernel_clone"), path).toBe(threaded);
      expect(report.split("\n")[0], path).toBe("source\tno-fork-entry");
      expect(report, path).not.toMatch(/^A\t/m);
      expect(readForkInstrumentCapabilities(module) & FORK_CAP_DYLINK_MAIN, path).toBe(0);
    }
  });

  // -ldl alone keeps fork for plugins; -Wl,--no-kandelo-fork-for-plugins
  // after it declares that they never fork, so the program links like one
  // without -ldl and the host admits the same plugins.
  it.each([
    ["without -ldl", () => fixture.programPath],
    ["declaring its plugins never fork", () => fixture.declaredPath],
  ])("loads plain and instrumented side modules and refuses ones that fork (%s)", async (_, path) => {
    const result = await runCentralizedProgram({
      programPath: path(),
      argv: [
        "no-fork-dlopen-main",
        NO_FORK_DLOPEN_PLAIN,
        NO_FORK_DLOPEN_INSTRUMENTED,
        NO_FORK_DLOPEN_FORKS,
        NO_FORK_DLOPEN_FORKS_RAW,
      ],
      execPrograms: new Map(fixture.libraries),
      useDefaultRootfs: false,
      timeout: 30_000,
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    const lines = result.stdout.trimEnd().split("\n");
    expect(lines).toHaveLength(4);
    expect(lines[0]).toBe(`${NO_FORK_DLOPEN_PLAIN} value 42`);
    expect(lines[1]).toBe(`${NO_FORK_DLOPEN_INSTRUMENTED} value 42`);
    expect(lines[2]).toContain(`${NO_FORK_DLOPEN_FORKS} ${refused(NO_FORK_DLOPEN_FORKS)}`);
    expect(lines[3]).toContain(`${NO_FORK_DLOPEN_FORKS_RAW} ${refused(NO_FORK_DLOPEN_FORKS_RAW)}`);
  }, 60_000);

  for (const [mode, library, expected] of [
    ["late", NO_FORK_DLOPEN_INSTRUMENTED, "late value 42"],
    ["early", NO_FORK_DLOPEN_INSTRUMENTED, "early value 42"],
    ["peer", NO_FORK_DLOPEN_INSTRUMENTED, "peer value 42"],
    ["late", NO_FORK_DLOPEN_PLAIN, "late value 42"],
    ["late", NO_FORK_DLOPEN_FORKS, `late ${refused(NO_FORK_DLOPEN_FORKS)}`],
  ] as const) {
    it(`threads call a side module across Workers (${mode}, ${library})`, async () => {
      const result = await runCentralizedProgram({
        programPath: fixture.threadsPath,
        argv: ["no-fork-dlopen-threads", mode, library],
        execPrograms: new Map(fixture.libraries),
        useDefaultRootfs: false,
        timeout: 30_000,
      });
      expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
      expect(result.stdout).toContain(expected);
    }, 60_000);
  }

  const runContinuation = (programPath: string, ...args: string[]) =>
    runCentralizedProgram({
      programPath,
      argv: ["no-fork-dlopen-continuation", ...args],
      execPrograms: new Map(fixture.libraries),
      useDefaultRootfs: false,
      timeout: 30_000,
    });

  it("continuations on two threads call a side module around a suspend", async () => {
    const result = await runContinuation(fixture.continuationPath, NO_FORK_DLOPEN_INSTRUMENTED);
    expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toBe("main 42 106\nthread 42 106\n");
  }, 60_000);

  // An uninstrumented function would vanish from a suspended stack unseen.
  for (const [resume, path] of [
    ["on demand", () => fixture.continuationPath],
    ["by replay", () => fixture.replayContinuationPath],
  ] as const) {
    it(`refuses an uninstrumented side module in a program whose continuations resume ${resume}`, async () => {
      const result = await runContinuation(path(), NO_FORK_DLOPEN_PLAIN);
      expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(3);
      expect(result.stdout).toContain(
        `${NO_FORK_DLOPEN_PLAIN}: this program uses fibers (guest-local continuations)`,
      );
    }, 60_000);
  }

  for (const [kind, path] of [
    ["without fork", () => fixture.continuationPath],
    ["with fork", () => fixture.forkingContinuationPath],
  ] as const) {
    for (const [who, stdout] of [
      ["main", "main 0 42\nthread 42 106\n"],
      ["thread", "main 42 106\nthread 0 42\n"],
    ] as const) {
      it(`a continuation suspends in a side module (${kind}, ${who})`, async () => {
        const result = await runContinuation(path(), NO_FORK_DLOPEN_INSTRUMENTED, who);
        expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
        expect(result.stdout).toBe(stdout);
      }, 60_000);
    }
  }

  // Only code that resumes on demand can rebuild frames of two modules.
  for (const [built, path, library] of [
    ["program", () => fixture.replayContinuationPath, NO_FORK_DLOPEN_INSTRUMENTED],
    ["side module", () => fixture.continuationPath, NO_FORK_DLOPEN_REPLAY],
  ] as const) {
    for (const [who, before] of [["main", ""], ["thread", "main 42 106\n"]] as const) {
      it(`names the side module a continuation cannot suspend in (${built} resumed by replay, ${who})`, async () => {
        const result = await runContinuation(path(), library, who);
        expect(result.stdout).toBe(before);
        expect(result.exitCode).toBe(SIGILL_STATUS);
        expect(result.hostDiagnostics.map((diagnostic) => diagnostic.message).join("\n")).toContain(
          `${library}: a fiber (guest-local continuation) was suspended`,
        );
      }, 60_000);
    }
  }

  // Without the barriers a Worker would call an empty table slot, so the
  // hosts refuse every mapping in an uninstrumented program that can start
  // threads (dylinkRefusesMapping in host/src/dylink.ts), and dlerror() says why.
  it("refuses to map modules into an uninstrumented threaded program", async () => {
    const result = await runCentralizedProgram({
      programPath: fixture.threadsRawPath,
      argv: ["no-fork-dlopen-threads", "late", NO_FORK_DLOPEN_PLAIN],
      execPrograms: new Map(fixture.libraries),
      useDefaultRootfs: false,
      timeout: 30_000,
    });
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain(
      `late refused: threaded program needs wasm-fork-instrument table barriers to load ${NO_FORK_DLOPEN_PLAIN}`,
    );
  }, 60_000);
});
