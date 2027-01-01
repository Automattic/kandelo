// Summarize measure.ts results: node summarize.mjs RESULTS_DIR...
// Each value is the median over the result directories (rounds).
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
const rounds = process.argv.slice(2);
const cells = new Map();
for (const directory of rounds) for (const file of readdirSync(directory)) {
  const { engine, size, part, variant, load, value } = JSON.parse(readFileSync(join(directory, file), "utf8"));
  const key = `${engine}|${size}|${part}|${variant}`;
  if (!cells.has(key)) cells.set(key, []);
  cells.get(key).push({ load, ...value });
}
const median = (v) => { const s = v.filter(Number.isFinite).sort((a, b) => a - b); return s.length ? (s[(s.length - 1) >> 1] + s[s.length >> 1]) / 2 : NaN; };
const pick = (engine, size, part, variant, get) => median((cells.get(`${engine}|${size}|${part}|${variant}`) ?? []).map((v) => { try { return get(v); } catch { return NaN; } }));
const f = (n, d = 0) => Number.isFinite(n) ? n.toFixed(d) : "-";
const MB = 1048576;
const engines = ["node", "chromium", "firefox", "webkit"];
const table = (title, head, rows) => { console.log(`\n${title}\n| ${head.join(" | ")} |\n|${head.map(() => "---").join("|")}|`); for (const r of rows) console.log(`| ${r.join(" | ")} |`); };
const both = (engine, size, part, get, d) => ["static", "shared"].map((v) => f(pick(engine, size, part, v, get), d));
const base = ["1k", "10k", "90k"];
table("Start, ms (static / shared)", ["engine", "size", "first", "second program", "later"], engines.flatMap((e) => base.map((s) =>
  [e, s, both(e, s, "start", (v) => v.first).join(" / "), both(e, s, "start", (v) => v.second).join(" / "), both(e, s, "start", (v) => v.later).join(" / ")])));
table("Fork, ms (static / shared)", ["engine", "size", "first", "child running"], engines.flatMap((e) => base.map((s) =>
  [e, s, both(e, s, "fork", (v) => v.first).join(" / "), both(e, s, "fork", (v) => v.childRuns).join(" / ")])));
for (const [part, title] of [["memory", "different programs"], ["same", "copies of one program"]])
  table(`Memory over an idle computer, MiB, ${title} (static / shared)`, ["engine", "size", "1", "2", "3", "4"], engines.flatMap((e) => base.filter((s) => cells.has(`${e}|${s}|${part}|shared`)).map((s) =>
    [e, s, ...[0, 1, 2, 4].map((i) => both(e, s, part, (v) => v.held[i] / MB).join(" / "))])));
table("Calls, ns (static / shared)", ["engine", "into library", "within program", "callback to program", "within library", "library data"], engines.map((e) =>
  [e, ...["intoLibrary", "withinProgram", "callback", "withinLibrary", "data"].map((k) => ["static", "shared"].map((v) => f(median(base.map((s) => pick(e, s, "call", v, (x) => x[k]))), 2)).join(" / "))]));
const compiles = [...cells].filter(([key]) => key.endsWith("|shared")).flatMap(([, runs]) => runs.map((run) => run.libraries?.compiles)).filter(Number.isFinite);
console.log(`\nLibrary compiles: ${compiles.length} runs, at most ${Math.max(...compiles)}`);
for (const [k, v] of cells) for (const r of v) if (r.error) console.log("ERROR", k, r.error.slice(0, 300), (r.log ?? "").slice(0, 300));
