import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import createReferenceStore from './reference_host.mjs';
import createTableJournal from './table_record_host.cjs';
const load = name => new WebAssembly.Module(readFileSync(new URL(name, import.meta.url)));
const journal = createTableJournal(false, false);
const store = createReferenceStore(load('./provider.wasm'), false, {
  bind: journal.bind,
  functions: ({ exports: { functions } }) => index => (index < functions.length ? functions.get(index) : null),
});
const parent = store.instantiate();
parent.instance.exports.__wasm_init_memory();
parent.instance.exports.prepare();
assert.equal(parent.instance.exports.verify(), 1);
parent.instance.exports.kandelo_fork_module_state_save(7);
assert.equal(journal.records.get(journal.key(4, 7, 1))[0][0], 4);
assert.equal(journal.records.get(journal.key(4, 7, 2))[0][0], 8);
const child = store.instantiate();
child.instance.exports.kandelo_fork_module_state_restore(7);
child.instance.exports.kandelo_fork_module_state_finish_restore(7);
assert.equal(child.instance.exports.verify(), 1);
parent.assertReleased();
child.assertReleased();
assert.equal(journal.pending.size, 0);
