// Drives fixtures/sdk_continuation.wat after instrumentation. The body holds
// an externref, an exnref, a funcref, an i31 and a GC struct across two
// suspends, then rethrows the exception it caught.
//
// With `fork`, the process forks while the continuation is suspended: the
// parent saves its scalar globals and module state as a fork does with no
// activation running, and a fresh child instance restores them from a copy
// of memory. Both processes then resume the continuation.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import createGcStore from './gc_recipe_host.mjs';
import createTableJournal from './table_record_host.cjs';

const load = name => new WebAssembly.Module(readFileSync(new URL(name, import.meta.url)));
const program = load('./program.wasm');
const fork = process.argv[2] === '1';
const caller = [0x60000, 0x58000, 0x60000];
const FORK_BUFFER = 0x70000;
const ACTIVATION = 7;

function process_(object) {
  const state = { object, same: 0 };
  state.h = {
    object: () => object,
    same: value => { assert.equal(value, state.object); state.same++; },
  };
  return state;
}

let instantiate;
let store;
if (fork) {
  const transit = new WebAssembly.Instance(load('./transit.wasm')).exports.transit;
  const journal = createTableJournal(false, false);
  let current;
  store = createGcStore(program, transit, false, {
    memory: () => new WebAssembly.Memory({ initial: 8 }),
    bind: (getInstance, memory) => ({ ...journal.bind(getInstance, memory), h: current.h }),
  });
  instantiate = state => {
    current = state;
    const { instance, memory } = store.instantiate();
    return { exports: instance.exports, memory };
  };
} else {
  instantiate = state => {
    const memory = new WebAssembly.Memory({ initial: 8 });
    const imports = { env: { memory }, h: state.h };
    for (const entry of WebAssembly.Module.imports(program)) {
      assert(entry.module in imports && entry.name in imports[entry.module], JSON.stringify(entry));
    }
    return { exports: new WebAssembly.Instance(program, imports).exports, memory };
  };
}

const window = guest => [guest.sp.value, guest.__stack_limit.value, guest.__stack_base.value];

function finish(guest, state, tracked) {
  assert.equal(guest.enter(1), 1);
  assert.deepEqual(window(guest), caller);
  assert.equal(state.same, 1);
  assert.equal(guest.cleared.value, tracked);
  let thrown;
  try { guest.enter(1); } catch (error) { thrown = error; }
  assert(thrown instanceof WebAssembly.Exception, String(thrown));
  assert(thrown.is(guest.thrown));
  assert.equal(thrown.getArg(guest.thrown, 0), 7);
  assert.equal(state.same, 2);
  assert.equal(guest.phase.value, 5);
  assert.deepEqual(window(guest), caller);
  assert.equal(guest.cleared.value, guest.tracked.value);
}

const parentState = process_({ owner: 'parent' });
const parent = instantiate(parentState);
const names = Object.keys(parent.exports);
assert(!names.some(name => name.startsWith('__kandelo_local_continuation_')), names.join());
assert.equal(names.includes('wpk_fork_state'), fork);
if (fork) parent.exports.wpk_fork_module_bootstrap();

assert.equal(parent.exports.enter(0), 1);
assert.deepEqual(window(parent.exports), caller);
assert.equal(parent.exports.phase.value, 3);
const tracked = parent.exports.tracked.value;
assert(tracked >= 5, `tracked ${tracked} references`);
assert.equal(parent.exports.cleared.value, 0);

if (fork) {
  const p = parent.exports;
  p.wpk_fork_unwind_begin(FORK_BUFFER);
  p.wpk_fork_unwind_end();
  p.wpk_fork_module_state_save(ACTIVATION);

  const childState = process_({ owner: 'child' });
  const child = instantiate(childState);
  new Uint8Array(child.memory.buffer).set(new Uint8Array(parent.memory.buffer));
  const c = child.exports;
  // The child's host supplies its own object for each saved externref.
  for (const id of store.brokerValues.keys()) c.__wpk_fork_ref_gc_publish_externref(id, childState.object);
  for (const id of store.recipes.keys()) c.__wpk_fork_ref_gc_allocate(id);
  for (const [id, recipe] of store.recipes) if (recipe.kind !== 0) c.__wpk_fork_ref_gc_fill(id);
  c.wpk_fork_module_state_restore(ACTIVATION);
  c.wpk_fork_module_state_finish_restore(ACTIVATION);
  c.wpk_fork_rewind_begin(FORK_BUFFER);
  c.wpk_fork_rewind_end();
  assert.equal(c.phase.value, 3);
  assert.equal(c.tracked.value, tracked);
  finish(c, childState, tracked);
}
finish(parent.exports, parentState, tracked);
