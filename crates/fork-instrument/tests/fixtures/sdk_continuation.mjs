// Drives fixtures/sdk_continuation.wat after instrumentation. Its argument
// is the scenario.
//
// `interleaved` keeps two continuations suspended at once and resumes them
// in turn. `tail` runs one whose last suspend is a tail call. In the others
// one body holds an externref, an exnref, a funcref,
// an i31 and a GC struct across two suspends, then rethrows the exception it
// caught.
//
// In `fork`, the process forks while the continuation is suspended: the
// parent saves its scalar globals and module state as a fork does with no
// activation running, and a fresh child instance restores them from a copy
// of memory. Both processes then resume the continuation.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import createGcStore from './gc_recipe_host.mjs';
import createTableJournal from './table_record_host.cjs';

const load = name => new WebAssembly.Module(readFileSync(new URL(name, import.meta.url)));
const program = load('./program.wasm');
const scenario = process.argv[2];
const fork = scenario === 'fork';
const caller = [0x60000, 0x58000, 0x60000];
const FORK_BUFFER = 0x70000;
const ACTIVATION = 7;
// Indices in the program's function table.
const BODY = 1;
const INTERLEAVED = 2;
const TAIL = 3;

function process_(object) {
  const state = { object, same: 0 };
  state.h = {
    object: () => object,
    same: value => { assert.equal(value, state.object); state.same++; },
  };
  return state;
}

// Only a program that can fork needs a host for its frames and references.
const RESUME = 'kandelo.continuation-resume.v3';
/** Puts the generated code of each saved call site in the site table. */
function resumeSites(getInstance, getMemory) {
  return {
    __kandelo_continuation_resume_sites_v3(activation, sites, count) {
      assert.equal(activation, 0);
      const instance = getInstance();
      const table = instance.exports.__kandelo_continuation_sites;
      const functions = instance.exports.__wpk_fork_resume_functions;
      const word = index => new DataView(getMemory().buffer).getUint32(sites + index * 4, true);
      const first = table.length;
      for (let site = 0; site < count; site++) {
        const code = load(`./site-${word(2 * site)}.${word(2 * site + 1)}.wasm`);
        const base = table.grow(1);
        new WebAssembly.Instance(code, {
          'program.0': new Proxy({}, {
            get: (_, name) => (name.startsWith('__wpk_fork_resume_function_')
              ? functions.get(Number(name.slice('__wpk_fork_resume_function_'.length)))
              : instance.exports[name]),
          }),
          resume: {
            base: new WebAssembly.Global({ value: 'i32' }, base),
            host_exception: WebAssembly.JSTag ?? new WebAssembly.Tag({ parameters: ['externref'] }),
          },
        });
      }
      return first;
    },
  };
}
const forks = WebAssembly.Module.imports(program).some(({ name }) => name === 'kernel_fork');
let current;
let store;
if (forks) {
  const transit = new WebAssembly.Instance(load('./transit.wasm')).exports.transit;
  const journal = createTableJournal(false, false);
  store = createGcStore(program, transit, false, {
    memory: () => new WebAssembly.Memory({ initial: 8 }),
    bind: (getInstance, memory) => ({
      ...journal.bind(getInstance, memory),
      h: current.h,
      [RESUME]: resumeSites(getInstance, () => memory),
    }),
  });
}
function instantiate(state) {
  if (!forks) {
    const memory = new WebAssembly.Memory({ initial: 8 });
    const instance = new WebAssembly.Instance(program, {
      h: state.h, env: { memory }, [RESUME]: resumeSites(() => instance, () => memory),
    });
    return { exports: instance.exports, memory };
  }
  current = state;
  const { instance, memory } = store.instantiate();
  return { exports: instance.exports, memory };
}

const window = guest => [guest.sp.value, guest.__stack_limit.value, guest.__stack_base.value];

function finish(guest, state, tracked) {
  assert.equal(guest.enter(BODY, 0, 1), 1);
  assert.deepEqual(window(guest), caller);
  assert.equal(state.same, 1);
  assert.equal(guest.cleared.value, tracked);
  let thrown;
  try { guest.enter(BODY, 0, 1); } catch (error) { thrown = error; }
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
assert.equal(names.some(name => name.startsWith('wpk_fork_')), forks);
if (forks) parent.exports.wpk_fork_module_bootstrap();

if (scenario === 'interleaved') {
  const guest = parent.exports;
  const enter = (continuation, argument, resume, suspended, counter) => {
    guest.select(continuation);
    assert.equal(guest.enter(INTERLEAVED, argument, resume), suspended);
    assert.equal(guest.counter.value, counter);
    assert.deepEqual(window(guest), caller);
  };
  enter(0, 3, 0, 1, 1);
  enter(1, 0, 0, 1, 2);
  enter(1, 0, 1, 1, 3);
  enter(0, 3, 1, 1, 4);
  enter(1, 0, 1, 0, 4);
  assert.equal(guest.result.value, 26);
  enter(0, 3, 1, 0, 4);
  assert.equal(guest.result.value, 28);
  process.exit(0);
}

if (scenario === 'tail') {
  const guest = parent.exports;
  const enter = (argument, resume, suspended) => {
    assert.equal(guest.enter(TAIL, argument, resume), suspended);
    assert.deepEqual(window(guest), caller);
  };
  enter(0, 0, 1);
  enter(0, 1, 0);
  guest.select(1);
  enter(1, 0, 1);
  enter(1, 1, 1);
  assert.equal(guest.counter.value, 1);
  enter(1, 1, 0);
  assert.equal(guest.counter.value, 1);
  process.exit(0);
}

assert.equal(parent.exports.enter(BODY, 0, 0), 1);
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
