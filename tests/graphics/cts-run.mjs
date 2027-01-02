#!/usr/bin/env node
/**
 * Plan and summarize chunked upstream dEQP runs (no guest execution here).
 *
 *   node tests/graphics/cts-run.mjs plan --suite gles2 --selector all --host chromium|firefox|webkit
 *     [--chunk-size N] [--chunks ID,ID] --out DIR
 *   node tests/graphics/cts-run.mjs summarize --out DIR [--strict]
 *   node tests/graphics/cts-run.mjs caselist --suite gles3 --host chromium [--subtree GROUP] --out DIR
 *   node tests/graphics/cts-run.mjs inventory --suite gles3 --from FILE --out FILE.txt.gz
 *
 * `plan` writes DIR/plan.json. Runners write DIR/<engine>/<chunk>.json.
 * `summarize` writes DIR/summary.json and DIR/cases.tsv and, with --strict,
 * exits 1 on any Fail/Crash/Timeout/Missing or other non-passing status.
 * Without it, it exits 1 only if an engine has no result for any case.
 * `caselist` writes a DIR/plan.json that makes the runner ask the
 * executable for its case list (DIR/<engine>/caselist.txt) instead of
 * running cases. `inventory` turns that list into a gzipped inventory and
 * prints the case count and SHA256 to record in cts-plan.mjs and
 * docs/graphics/cts-coverage-v1.md.
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { buildPlan, checkHost, filterChunks, inventoryFromCaselist, suiteSpec } from "./cts-plan.mjs";
import { strictVerdict, summarize, withoutResults } from "./cts-accounting.mjs";

function options(argv) {
  const result = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!arg.startsWith("--")) throw new Error(`Unexpected argument ${arg}`);
    const key = arg.slice(2);
    if (key === "strict") { result.strict = true; continue; }
    if (i + 1 >= argv.length) throw new Error(`${arg} needs a value`);
    result[key] = argv[++i];
  }
  return result;
}

export function planCommand(opts) {
  if (!opts.out) throw new Error("--out is required");
  const chunkSize = opts["chunk-size"] === undefined ? undefined : Number(opts["chunk-size"]);
  checkHost(opts.host);
  const plan = filterChunks(buildPlan({ suite: opts.suite, selector: opts.selector ?? "all", chunkSize }), opts.chunks);
  mkdirSync(resolve(opts.out), { recursive: true });
  writeFileSync(join(resolve(opts.out), "plan.json"), JSON.stringify(plan) + "\n");
  return plan;
}

export function caselistCommand(opts) {
  if (!opts.out) throw new Error("--out is required");
  checkHost(opts.host);
  suiteSpec(opts.suite);
  const plan = { version: 2, mode: "caselist", suite: opts.suite, subtree: opts.subtree, caseCount: 0, chunks: [] };
  mkdirSync(resolve(opts.out), { recursive: true });
  writeFileSync(join(resolve(opts.out), "plan.json"), JSON.stringify(plan) + "\n");
  return plan;
}

export function inventoryCommand(opts) {
  if (!opts.from || !opts.out) throw new Error("--from and --out are required");
  const result = inventoryFromCaselist(opts.suite, readFileSync(resolve(opts.from), "utf8"));
  mkdirSync(dirname(resolve(opts.out)), { recursive: true });
  // Node's gzip header carries no name and a zero mtime, so the bytes are
  // a function of the list alone.
  writeFileSync(resolve(opts.out), gzipSync(result.inventory, { level: 9 }));
  return result;
}

export function readResults(out) {
  const results = {};
  for (const entry of readdirSync(out, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const dir = join(out, entry.name);
    results[entry.name] = readdirSync(dir).filter(name => name.endsWith(".json"))
      .map(name => JSON.parse(readFileSync(join(dir, name), "utf8")));
  }
  return results;
}

export function summarizeCommand(opts) {
  if (!opts.out) throw new Error("--out is required");
  const out = resolve(opts.out), planPath = join(out, "plan.json");
  if (!existsSync(planPath)) throw new Error(`${planPath} is missing; run the plan step first`);
  const plan = JSON.parse(readFileSync(planPath, "utf8"));
  const engines = opts.engines ? opts.engines.split(",") : null;
  const results = readResults(out);
  for (const engine of engines ?? []) results[engine] ??= [];
  const { summary, tsv } = summarize(plan, results);
  writeFileSync(join(out, "summary.json"), JSON.stringify(summary, null, 2) + "\n");
  writeFileSync(join(out, "cases.tsv"), tsv);
  return { summary, verdict: strictVerdict(summary), empty: withoutResults(summary) };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  try {
    const [command, ...rest] = process.argv.slice(2);
    const opts = options(rest);
    if (command === "plan") {
      const plan = planCommand(opts);
      console.log(`planned ${plan.caseCount} ${plan.suite} cases in ${plan.chunks.length} chunks`);
    } else if (command === "summarize") {
      const { summary, verdict, empty } = summarizeCommand(opts);
      for (const [engine, data] of Object.entries(summary.engines)) {
        console.log(`${engine}: ${Object.entries(data.totals).filter(([, n]) => n).map(([s, n]) => `${s} ${n}`).join(", ")}`
          + (data.crashedChunks.length ? `; ${data.crashedChunks.length} chunk(s) with a guest crash, deadline or absent result (see summary.json crashedChunks)` : ""));
      }
      for (const error of summary.accountingErrors) console.log(`accounting error: ${error}`);
      for (const reason of empty) console.error(`error: ${reason}`);
      if (empty.length) process.exit(1);
      if (opts.strict && !verdict.ok) {
        for (const reason of verdict.reasons) console.error(`strict: ${reason}`);
        process.exit(1);
      }
    } else if (command === "caselist") {
      caselistCommand(opts);
      console.log(`planned a ${opts.suite} case-list run`);
    } else if (command === "inventory") {
      const { cases, sha256 } = inventoryCommand(opts);
      console.log(`${opts.suite} inventory: ${cases} cases, sha256 ${sha256}`);
    } else throw new Error("usage: cts-run.mjs plan|summarize|caselist|inventory [options]");
  } catch (error) {
    console.error(String(error?.message ?? error));
    process.exit(2);
  }
}
