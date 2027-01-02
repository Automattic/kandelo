import assert from 'node:assert/strict';
import createForkHost, { CAPTURE } from './fork_host.mjs';
const wide = process.argv[2] === '1';
const originalCount = Number(process.argv[3]);
const exports = process.argv[4].trim().split('\n').map(line => line.split('\t'));
const callback = value => value + 10;
const host = createForkHost(wide, { bind(imports) { Object.assign(imports.h, { callback }); } });
function catalogued(run) {
  const entries = run.instance.exports;
  assert.equal(entries.starts.value, 0, 'an instance does not fill its memory');
  const functions = entries.__kandelo_fork_function_catalog;
  assert.equal(functions.length, originalCount + 1, 'private helpers have no source function ordinal');
  for (const [ordinal, name] of exports) {
    // The bootstrap has taken the name, and calls the source's function.
    if (name === '__wasm_init_memory') assert.notEqual(functions.get(Number(ordinal)), entries[name]);
    else assert.equal(functions.get(Number(ordinal)), entries[name], name);
  }
  assert.equal(functions.get(originalCount), entries.__wasm_init_memory);
  assert.throws(() => functions.grow(1), RangeError);
  return run;
}
const parent = catalogued(host.instantiate());
parent.instance.exports.__kandelo_fork_function_catalog.get(originalCount)();
assert.equal(parent.instance.exports.starts.value, 1);
parent.state.results = [13, CAPTURE];
assert.equal(parent.instance.exports.checkpoint(), 1);
const frames = host.capture(parent, parent.instance.exports.checkpoint);
assert.equal(frames.length, 1);
const child = host.forkChild(parent);
assert.equal(host.resumeCode(child.instance, frames, 0)(), 1, 'the frame holds the child\'s own function');
assert.equal(child.instance.exports.function.value, child.instance.exports.callback);
assert.equal(child.instance.exports.starts.value, 1);
assert.equal(child.instance.exports.kandelo_fork_state(), 0);
child.assertReleased();
