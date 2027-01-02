import assert from 'node:assert/strict';
import createForkHost, { CAPTURE, load } from './fork_host.mjs';
const imported = load('./imported.wasm');
const wide = process.argv[2] === '1';
const index = value => wide ? BigInt(value) : value;
const originalCount = Number(process.argv[3]);
const exports = process.argv[4].trim().split('\n')
  .map(line => line.split('\t'));
const directories = new WeakMap();
const host = createForkHost(wide, {
  lookupStatic(value, instance) { return directories.get(instance)?.ordinals.get(value); },
  bind(imports) {
    Object.assign(imports.h, {
      callback: value => value + 10,
      root: new WebAssembly.Instance(imported).exports.root,
    });
  },
});
const { store, transit } = host;
function instantiate() {
  return catalogued(host.instantiate());
}
function catalogued(run) {
  const entries = run.instance.exports;
  assert.equal(entries.starts.value, 0, 'native start is deferred');
  const functions = entries.__wpk_fork_function_catalog;
  assert.equal(functions.length, originalCount + 1, 'private helpers have no source function ordinal');
  for (const [ordinal, name] of exports) assert.equal(functions.get(Number(ordinal)), entries[name], name);
  assert.equal(functions.get(originalCount), entries.wpk_fork_module_bootstrap);
  assert.throws(() => functions.grow(1), RangeError);
  const table = entries.__wpk_fork_static_root_catalog;
  assert.equal(table.length, 7);
  for (let ordinal = 0; ordinal < table.length; ordinal++) assert.equal(table.get(ordinal), null);
  entries.__wpk_fork_static_root_harvest();
  const first = Array.from({ length: table.length }, (_, ordinal) => table.get(ordinal));
  entries.__wpk_fork_static_root_harvest();
  for (let ordinal = 0; ordinal < table.length; ordinal++) assert.equal(table.get(ordinal), first[ordinal]);
  assert.equal(first[1], entries.root.value);
  assert.equal(first[2], 7);
  assert.equal(first[3], entries.array.value);
  assert.equal(first[4], entries.default.get(index(0)));
  assert.equal(first[4], entries.default.get(index(1)), 'table initializer evaluates once');
  const ordinals = new WeakMap();
  const weak = first.map((value, ordinal) => {
    if (typeof value !== 'object' || value === null) return { deref: () => value };
    ordinals.set(value, ordinal);
    return new WeakRef(value);
  });
  for (let ordinal = 0; ordinal < table.length; ordinal++) table.set(ordinal, null);
  directories.set(run.instance, { ordinals, weak });
  return run;
}
const parent = instantiate();
const functionCatalog = parent.instance.exports.__wpk_fork_function_catalog;
functionCatalog.get(originalCount)();
parent.instance.exports.wpk_fork_module_bootstrap();
assert.equal(parent.instance.exports.starts.value, 1);
parent.instance.exports.initialize_values();
assert.equal(parent.instance.exports.values.get(index(2)), directories.get(parent.instance).weak[5].deref());
assert.equal(parent.instance.exports.active.get(index(0)), directories.get(parent.instance).weak[6].deref());
parent.state.results = [13, CAPTURE];
assert.equal(parent.instance.exports.checkpoint(), 1);
parent.instance.exports.drop_roots();
const frames = host.capture(parent, parent.instance.exports.checkpoint);
assert.equal(frames.length, 1);
assert.equal(store.staticRecipes.size, 6);
assert.equal(store.recipes.size, 1, 'only i31 needs a value recipe; static aggregates are not cloned');
assert([...store.recipes.values()].every(recipe => recipe.kind === 0));
const child = host.forkChild(parent, undefined, (run, ordinal) => {
  if (!directories.has(run.instance)) catalogued(run);
  const value = directories.get(run.instance).weak[ordinal].deref();
  assert.notEqual(value, undefined);
  assert.notEqual(value, directories.get(parent.instance).weak[ordinal].deref());
  return value;
});
assert.equal(host.resumeCode(child.instance, frames, 0)(), 1);
assert.equal(child.instance.exports.starts.value, 1);
assert.equal(child.instance.exports.wpk_fork_state(), 0);
assert.throws(() => child.instance.exports.initialize_values(), WebAssembly.RuntimeError);
assert.equal(child.instance.exports.__wpk_fork_static_root_catalog.get(0), null);
child.assertReleased();
