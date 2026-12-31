import assert from 'node:assert/strict';
import createForkHost, { CAPTURE } from './fork_host.mjs';
const wide = process.argv[2] === '1';
const names = process.argv[3].trim().split('\n');
const callback = value => value + 10;
const host = createForkHost(wide, { bind(imports) { Object.assign(imports.h, { callback }); } });
/** The index of each exported function, in the order of `names`. */
function indices(run) {
  const entries = run.instance.exports;
  assert.equal(entries.starts.value, 0, 'an instance does not fill its memory');
  const functions = [];
  for (let found; (found = entries.__kandelo_fork_function(functions.length)) !== null;) functions.push(found);
  assert.equal(new Set(functions).size, functions.length, 'every function has one index');
  assert.equal(entries.__kandelo_fork_function(-1), null);
  return names.map((name) => {
    const index = functions.indexOf(entries[name]);
    assert.notEqual(index, -1, name);
    return index;
  });
}
const parent = host.instantiate();
const numbered = indices(parent);
parent.instance.exports.__wasm_init_memory();
assert.equal(parent.instance.exports.starts.value, 1);
parent.state.results = [13, CAPTURE];
assert.equal(parent.instance.exports.checkpoint(), 1);
const frames = host.capture(parent, parent.instance.exports.checkpoint);
assert.equal(frames.length, 1);
assert.deepEqual(indices(host.instantiate()), numbered, 'another instance has the same indices');
const child = host.forkChild(parent);
assert.equal(host.resumeCode(child.instance, frames, 0)(), 1, 'the frame holds the child\'s own function');
assert.equal(child.instance.exports.function.value, child.instance.exports.callback);
assert.equal(child.instance.exports.starts.value, 1);
assert.equal(child.instance.exports.kandelo_fork_state(), 0);
child.assertReleased();
