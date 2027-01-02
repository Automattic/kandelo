// The fork host of the fixtures that support/resume.rs runs: linked frame
// storage, and the generated code that resumes the saved frames.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import createGcStore from './gc_recipe_host.mjs';
import createTableJournal from './table_record_host.cjs';

export const load = name =>
  new WebAssembly.Module(readFileSync(new URL(name, import.meta.url)));

/** Where a capture's root prefix is, and the page its frame nodes start in. */
const ROOT = 512;
const NODES = 0x20000;
/** What `h.fork` returns to start a capture. The program never sees it. */
export const CAPTURE = Symbol('capture');

export default function createForkHost(wide, options = {}) {
  const program = load('./program.wasm');
  const pointer = value => (wide ? BigInt(value) : value);
  const header = wide ? 32 : 24;
  const transit = new WebAssembly.Instance(load('./transit.wasm')).exports.transit;
  const tables = createTableJournal(wide, wide);
  const states = new WeakMap();

  const store = createGcStore(program, transit, wide, {
    ...options,
    memory: () => new WebAssembly.Memory({ initial: pointer(4), address: wide ? 'i64' : 'i32' }),
    bind(getInstance, memory) {
      const tag = new WebAssembly.Tag({ parameters: [] });
      const view = () => new DataView(memory.buffer);
      const state = {
        tag, memory, tables: undefined, forkStackPointer: undefined,
        // What the next forks return: values, or CAPTURE.
        results: [], forks: 0, operands: [],
        reservations: 0, exhaustedAt: 0,
        /** The frames of the capture under way, innermost first. */
        frames: [],
      };
      const imports = tables.bind(getInstance, memory);
      state.tables = tables.bindings.at(-1);
      states.set(memory, state);
      imports.env.__wpk_fork_unwind = tag;
      imports['kandelo.fork-resume.v1'] = {
        __kandelo_fork_frame_reserve_v1(size) {
          const node = NODES + state.reservations++ * 4096;
          assert(Number(size) + header <= 4096);
          const previous = state.frames.at(-1)?.node ?? 0;
          if (wide) view().setBigUint64(node + 8, BigInt(previous), true);
          else view().setUint32(node + 8, previous, true);
          state.frames.push({ node, size: Number(size), committed: false });
          return pointer(node + header + Number(state.reservations === state.exhaustedAt));
        },
        __kandelo_fork_frame_commit_v1(payload) {
          const frame = state.frames.at(-1);
          assert.equal(Number(payload), frame.node + header);
          assert(!frame.committed);
          const word = offset => view().getUint32(frame.node + header + offset, true);
          Object.assign(frame, {
            committed: true, ordinal: word(0), call: word(4), selector: word(8), vector: word(12),
          });
          const vector = store.vectors[frame.vector];
          assert.equal(vector.values.length, vector.expected, 'a frame has all its references');
        },
        // Storage ran out at the frame just committed: that fork fails, and
        // the frame goes on from here.
        __kandelo_fork_resume_in_place_v1() {
          const instance = getInstance();
          const frames = finishCapture(instance);
          store.republish(instance);
          restoreGlobals(instance);
          instance.exports.__kandelo_fork_resume_in_place.set(0, resumeCode(instance, frames, -1));
        },
      };
      Object.assign(imports.h, {
        fork(...operands) {
          state.operands.push(operands);
          const result = state.results[state.forks++];
          assert.notEqual(result, undefined, 'an unexpected fork');
          state.forkStackPointer = Number(getInstance().exports.sp?.value);
          if (result !== CAPTURE) return result;
          state.reservations = 0;
          state.frames = [];
          getInstance().exports.wpk_fork_unwind_begin(pointer(ROOT));
          return -999;
        },
        same: (left, right) => Number(left === right),
      });
      options.bind?.(imports, state);
      return imports;
    },
  });

  /** End the capture and return its frames, outermost first. */
  function finishCapture(instance) {
    const { frames } = stateOf(instance);
    assert(frames.length > 0 && frames.every(frame => frame.committed));
    instance.exports.wpk_fork_unwind_end();
    assert.equal(instance.exports.wpk_fork_state(), 0);
    return frames.toReversed();
  }
  function restoreGlobals(instance) {
    instance.exports.wpk_fork_rewind_begin(pointer(ROOT));
    instance.exports.wpk_fork_rewind_end();
  }
  /** The function that resumes `frames`, whose fork returns `leaf`. */
  function resumeCode(instance, frames, leaf) {
    const shape = frames.map(({ ordinal, call }) => `${ordinal}.${call}`).join('-');
    const code = load(`./resume-${shape}.wasm`);
    const functions = instance.exports.__wpk_fork_resume_functions;
    const imports = {
      'program.0': new Proxy({}, {
        get: (_, name) => (name.startsWith('__wpk_fork_resume_function_')
          ? functions.get(Number(name.slice('__wpk_fork_resume_function_'.length)))
          : instance.exports[name]),
      }),
      resume: {
        'cursor.0': new WebAssembly.Global(
          { value: wide ? 'i64' : 'i32', mutable: true }, pointer(frames[0].node)),
        depth: new WebAssembly.Global({ value: 'i32', mutable: true }, 0),
        leaf: () => leaf,
      },
    };
    return new WebAssembly.Instance(code, imports).exports.resume;
  }

  const instances = new WeakMap();
  const stateOf = instance => states.get(instances.get(instance).memory);
  function instantiate() {
    const run = store.instantiate();
    instances.set(run.instance, run);
    return Object.assign(run, { state: stateOf(run.instance) });
  }
  /** Run `call`, which must end in a capture, and return the saved frames. */
  function capture(run, call) {
    assert.throws(call, error =>
      error instanceof WebAssembly.Exception && error.is(run.state.tag));
    assert(run.state.frames.length > 0);
    tables.records.clear();
    run.instance.exports.wpk_fork_module_state_save(7);
    const frames = finishCapture(run.instance);
    run.assertReleased();
    return frames;
  }
  /**
   * A fresh instance that holds a copy of what `parent` saved. `externref`
   * maps the parent's host values to the child's, and `staticRoot` names the
   * child's object of a static root ordinal.
   */
  function forkChild(parent, externref, staticRoot) {
    for (let slot = 0; slot < transit.length; slot++) transit.set(slot, null);
    const child = instantiate();
    const { exports } = child.instance;
    new Uint8Array(child.memory.buffer).set(new Uint8Array(parent.memory.buffer));
    for (const [id, value] of store.brokerValues) {
      exports.__wpk_fork_ref_gc_publish_externref(id, externref(value, child));
    }
    for (const [recipe, ordinal] of store.staticRecipes) {
      transit.set(recipe + 1, staticRoot(child, ordinal));
    }
    for (const recipe of store.recipes.keys()) exports.__wpk_fork_ref_gc_allocate(recipe);
    for (const [id, recipe] of store.recipes) {
      if (recipe.kind !== 0) exports.__wpk_fork_ref_gc_fill(id);
    }
    exports.wpk_fork_module_state_restore(7);
    exports.wpk_fork_module_state_finish_restore(7);
    restoreGlobals(child.instance);
    return child;
  }
  return { program, store, transit, tables, instantiate, capture, forkChild, resumeCode };
}
