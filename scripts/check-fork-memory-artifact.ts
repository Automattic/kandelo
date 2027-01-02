/** Validate benchmark artifacts outside measured transform processes. */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { prepareRuntimeMetadataXtask } from "./package-runtime-file";
import createReferenceStore from "../crates/fork-instrument/tests/fixtures/reference_host.mjs";
import createTableJournal from "../crates/fork-instrument/tests/fixtures/table_record_host.cjs";

const bytes = readFileSync(process.argv[2]);
const module = new WebAssembly.Module(bytes);
const contractOnly = process.argv[3] === "--contract-only";
const repoRoot = join(import.meta.dirname, "..");
const [verdict] = JSON.parse(execFileSync(
  prepareRuntimeMetadataXtask(repoRoot), ["artifact-policy", "--requests", "-"],
  {
    cwd: repoRoot, encoding: "utf8",
    input: JSON.stringify([{ path: resolve(process.argv[2]!), mode: contractOnly ? "inspect" : "contract" }]),
  },
));
assert.deepEqual(verdict.failures, []);
// Package programs need the full kernel and VFS to execute. This mode checks
// compilation and the production artifact contract without invoking a guest.
if (contractOnly) {
  console.log(JSON.stringify({ valid: true, scope: "compile-and-contract" }));
  process.exit(0);
}
const tables = createTableJournal(false, false);
const store = createReferenceStore(module, false, {
  memory: () => new WebAssembly.Memory({
    initial: 256,
    maximum: 65_536,
    shared: true,
  }),
  bind(getInstance, memory) {
    const imports = tables.bind(getInstance, memory);
    imports.kernel = { kernel_fork: () => 13 };
    return imports;
  },
});
const run = store.instantiate();
const exports = run.instance.exports;
(exports.wpk_fork_module_bootstrap as () => void)();
// Arithmetic fixtures have no source exports. Their first local function
// comes after the imports, whose number the instrumenter changed.
const imported = WebAssembly.Module.imports(module).filter(({ kind }) => kind === "function").length;
const invoke = exports.root ?? (exports.__kandelo_fork_function_v1 as (index: number) => unknown)(imported);
assert.equal(typeof invoke, "function");
assert.equal((invoke as () => number)(), 13);
assert.equal((exports.wpk_fork_state as () => number)(), 0);
run.assertReleased();
console.log(JSON.stringify({ valid: true, normalResult: 13 }));
