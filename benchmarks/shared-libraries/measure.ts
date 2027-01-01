/**
 * Compare the generated library shared and static on one engine.
 *
 *   npx tsx measure.ts ENGINE SIZES_DIR RESULTS_DIR SIZE[:PART,PART...]...
 *
 * ENGINE is node, chromium, firefox or webkit. SIZES_DIR holds build.sh
 * outputs. Parts are start, fork, call, memory and same (all by default).
 * Every part runs in a new engine process. See README.md.
 *
 * WHY TypeScript: it drives the Node host API and Playwright.
 */
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { loadavg } from "node:os";
import { join, resolve } from "node:path";
import { type Engine, type EngineName, settle, startEngine } from "./engines";
import type { TimedRun } from "./computer";

type Variant = "shared" | "static";

const median = (values: number[]): number => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length % 2 ? sorted[sorted.length >> 1]! : (sorted[sorted.length / 2 - 1]! + sorted[sorted.length / 2]!) / 2;
};
const numbers = (output: string, word: string): number[][] =>
  output.split("\n").filter((line) => line.startsWith(`${word} `)).map((line) => line.split(" ").slice(1).map(Number));

async function measure(part: string, variant: Variant, engine: Engine): Promise<unknown> {
  const one = "/bin/one", two = "/bin/two";
  const check = (run: TimedRun) => {
    if (run.code !== 0) throw new Error(`exit ${run.code}: ${run.output}`);
    return run;
  };
  if (part === "start") {
    const first = check(await engine.run([one, "start"]));
    const second = check(await engine.run([two, "start"]));
    const later: TimedRun[] = [];
    for (let i = 0; i < 10; i++) later.push(check(await engine.run([i % 2 ? two : one, "start"])));
    const { libraries, compiles, compileMs } = await engine.stats();
    return {
      first: first.ready, second: second.ready, later: median(later.map(({ ready }) => ready)),
      laterRange: [Math.min(...later.map(({ ready }) => ready)), Math.max(...later.map(({ ready }) => ready))],
      compiles, compileMs, libraries,
    };
  }
  if (part === "fork") {
    const run = check(await engine.run([one, "fork", "12"]));
    const rows = numbers(run.output, "fork");
    const { libraries } = await engine.stats();
    return {
      first: rows[0]![0], childRuns: median(rows.slice(2).map(([running]) => running!)),
      total: median(rows.slice(2).map(([, total]) => total!)),
      libraries,
    };
  }
  if (part === "call") {
    const count = 20_000_000;
    const rows = numbers(check(await engine.run([one, "call", String(count)])).output, "call").slice(2);
    const each = (column: number) => Math.min(...rows.map((row) => row[column]!)) * 1e6 / count;
    return { intoLibrary: each(0), withinProgram: each(1), callback: each(2), withinLibrary: each(3), data: each(4) };
  }
  await settle(6000);
  const empty = await engine.footprint();
  const held: number[] = [];
  // `memory`: four programs. `same`: one program four times.
  for (const n of part === "same" ? [1, 1, 1, 1] : [1, 2, 3, 4]) {
    await engine.hold(`/bin/${variant}-${n}`);
    await settle(3000);
    held.push(await engine.footprint());
  }
  // Compiled code settles as engines finish optimizing in the background.
  await settle(3000);
  held.push(await engine.footprint());
  return { empty, held: held.map((bytes) => bytes - empty) };
}

const [engineName, sizesDir, resultsDir, ...sizes] = process.argv.slice(2);
const { buildImage } = await import("../../host/test/support/shared-library-computer");
const results = resolve(resultsDir!);
mkdirSync(results, { recursive: true });
for (const spec of sizes) {
  const [size, parts] = spec.split(":");
  const directory = resolve(sizesDir!, size!);
  for (const part of parts ? parts.split(",") : ["start", "fork", "call", "memory", "same"]) {
    for (const variant of ["shared", "static"] as Variant[]) {
      if (!existsSync(join(directory, `${variant}-1.wasm`))) continue;
      const holds = part === "memory" || part === "same";
      const program = (kind: string, n: number) => join(directory, `${kind}-${n % 2 ? 1 : 2}.wasm`);
      const library = { "/usr/lib/libscale.so": join(directory, "libscale.so") };
      const image = join(directory, holds ? "memory.image" : `${variant}.image`);
      if (!existsSync(image)) {
        writeFileSync(image, await buildImage(holds
          // Both variants boot the same image, so both start from the same
          // memory. Separate files are separate programs to the kernel and
          // the engine, whatever their bytes.
          ? { ...library, ...Object.fromEntries(["static", "shared"].flatMap((kind) =>
              [1, 2, 3, 4].map((n) => [`/bin/${kind}-${n}`, program(kind, n)]))) }
          : { "/bin/one": program(variant, 1), "/bin/two": program(variant, 2), ...(variant === "static" ? {} : library) }));
      }
      const engine = await startEngine(engineName as EngineName, sizesDir!);
      let value: unknown;
      try {
        await engine.boot(image);
        value = await measure(part, variant, engine);
      } catch (error) {
        value = { error: String(error).slice(0, 2000), log: await engine.errors().catch(() => "") };
      } finally {
        await engine.close();
      }
      const record = { engine: engineName, size, part, variant, load: loadavg()[0], value };
      writeFileSync(join(results, `${engineName}-${size}-${part}-${variant}.json`), JSON.stringify(record, null, 1));
      console.log(JSON.stringify(record));
    }
  }
}
process.exit(0);
