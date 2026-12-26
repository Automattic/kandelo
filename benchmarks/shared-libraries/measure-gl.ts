/**
 * Compare the GL driver shared and static on one engine.
 *
 *   npx tsx measure-gl.ts ENGINE WORK_DIR [ROUNDS] [PART]
 *
 * ENGINE is node, chromium, firefox or webkit. WORK_DIR gets the images and
 * one JSON record a round. Every variant of every round runs in a new engine
 * process, and the rounds alternate which goes first. PART is one of
 *
 *   time    start time, and the cost of a GL call from a program and from a
 *           library (the default)
 *   memory  memory of four different programs that drew a frame and stay
 *
 * See README.md.
 *
 * WHY TypeScript: it drives the Node host API and Playwright.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { loadavg } from "node:os";
import { join, resolve } from "node:path";
import { type Engine, type EngineName, root, settle, startEngine } from "./engines";
import type { TimedRun } from "./machine";

const { buildImage } = await import("../../host/test/support/shared-library-machine");
const { buildSharedGlFixture, SHARED_GL_PROGRAM } = await import("../../host/test/support/shared-gl-fixture");
const { sharedMemoryProgramPath } = await import("../../host/src/shared-memory-program");
const { resolveBinary } = await import("../../host/src/binary-resolver");

const [engineName, workDir, rounds = "5", part = "time"] = process.argv.slice(2);
const work = resolve(workDir!);
mkdirSync(work, { recursive: true });
const variants = ["shared", "static"] as const;
type Variant = (typeof variants)[number];
const image = (name: string) => join(work, `${name}.image`);

/** `bytes` as another program: the same code with a section that names it.
 * Engines share the compiled code of modules with equal bytes. */
const numbered = (bytes: Uint8Array, n: number): Uint8Array =>
  Buffer.concat([bytes, Uint8Array.of(0, 3, 1, 0x6e /* "n" */, n)]);

/** One image for both variants, so both start from the same memory. */
function memoryFiles(files: (variant: Variant) => Record<string, string>): Record<string, string> {
  const all = { ...files("shared") };
  for (const variant of variants) {
    const program = readFileSync(files(variant)[SHARED_GL_PROGRAM]!);
    for (let n = 1; n <= 4; n++) {
      const ordinary = join(work, `${variant}-${n}.wasm`), grouped = `${ordinary}.grouped`;
      writeFileSync(ordinary, numbered(program, n));
      // The host accepts a grouped build only of the exact program.
      execFileSync(join(root, "sdk/bin/wasm32posix-shared-memory"), [ordinary, "-o", grouped], { stdio: "pipe" });
      all[`/bin/${variant}-${n}`] = ordinary;
      all[sharedMemoryProgramPath(createHash("sha256").update(readFileSync(ordinary)).digest("hex"))] = grouped;
    }
  }
  return all;
}

if (![...variants, "memory"].every((name) => existsSync(image(name)))) {
  const fixture = buildSharedGlFixture();
  for (const variant of variants) writeFileSync(image(variant), await buildImage(fixture.files(variant)));
  writeFileSync(image("memory"), await buildImage(memoryFiles(fixture.files)));
  rmSync(fixture.directory, { recursive: true });
  writeFileSync(join(work, "kandelo_gpu_executor32.wasm"), readFileSync(resolveBinary("kandelo_gpu_executor32.wasm")));
}

const median = (values: number[]): number => [...values].sort((a, b) => a - b)[values.length >> 1]!;
const checked = (run: TimedRun): TimedRun => {
  if (run.code !== 0) throw new Error(`exit ${run.code}: ${run.output}`);
  return run;
};

async function time(engine: Engine, variant: Variant) {
  const start = async (mode: string) => checked(await engine.run([SHARED_GL_PROGRAM, mode])).ready;
  await engine.boot(image(variant), true);
  const first = await start("main");
  const later: number[] = [], frame: number[] = [];
  for (let i = 0; i < 9; i++) { later.push(await start("main")); frame.push(await start("frame")); }
  // Columns: get-error, uniform, draw from the program, then from the
  // library. The last rounds run optimized code.
  const calls = checked(await engine.run([SHARED_GL_PROGRAM, "call", "1000000"])).output.split("\n")
    .filter((line) => line.startsWith("call ")).slice(2).map((line) => line.split(" ").slice(1).map(Number));
  const [getError, uniform, draw, libraryGetError, libraryUniform, libraryDraw] =
    calls[0]!.map((_, column) => Math.min(...calls.map((row) => row[column]!)));
  return {
    first, later: median(later), frame: median(frame),
    getError, uniform, draw, libraryGetError, libraryUniform, libraryDraw,
  };
}

/** The least and most memory seen, in bytes. WHY the least: engines keep
 * garbage for long, WebKit up to 2 GB of it for a minute, and one reading can
 * fall anywhere in that. The least is what the programs need. */
async function footprints(engine: Engine, samples: number) {
  const seen: number[] = [];
  for (let i = 0; i < samples; i++) { await settle(4000); seen.push(await engine.footprint()); }
  return { least: Math.min(...seen), most: Math.max(...seen) };
}

async function memory(engine: Engine, variant: Variant) {
  await engine.boot(image("memory"), true);
  const idle = await footprints(engine, 4);
  for (let n = 1; n <= 4; n++) await engine.hold(`/bin/${variant}-${n}`);
  return { idle, running: await footprints(engine, 20), guest: await engine.groupMemory() };
}

for (let round = 0; round < Number(rounds); round++) {
  for (const variant of round % 2 ? [...variants].reverse() : variants) {
    const engine = await startEngine(engineName as EngineName, work);
    try {
      const value = part === "time" ? await time(engine, variant) : await memory(engine, variant);
      const record = { engine: engineName, part, variant, round, load: loadavg()[0], ...value };
      writeFileSync(join(work, `${engineName}-${part}-${variant}-${round}.json`), JSON.stringify(record, null, 1));
      console.log(JSON.stringify(record));
    } catch (error) {
      console.error(`${engineName} ${variant}: ${String(error)} ${await engine.errors().catch(() => "")}`);
      process.exitCode = 1;
    } finally {
      await engine.close();
    }
  }
}
process.exit();
