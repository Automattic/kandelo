// Forks at every point of a run and compares with the program before
// instrumentation, given the same fork results: in a fresh instance, as a fork
// child resumes; again from inside the generated code; and in the same
// instance, for a fork that runs out of frame storage at each frame in turn.
import assert from 'node:assert/strict';
import createForkHost, { CAPTURE, load } from './fork_host.mjs';

const wide = process.argv[2] === '1';
/**
 * `root`: the function to run, with each of `arguments`, in which "token" is a
 * host object. `prepare` runs once before it, and `verify` returns 1 after it.
 */
const { root = 'root', runs, prepare, verify } = JSON.parse(process.argv[3]);
/** An exception of the host's own, which the program can catch and rethrow. */
const RAISED = { message: 'raised by the host' };

/** The imports whose results do not depend on the instance they run in. */
function hostImports(token) {
  return {
    value: () => token,
    check(value) { assert.equal(value, token); return 21; },
    raise() { throw RAISED; },
  };
}
const bind = (call, token) => call.map(value => (value === 'token' ? token : value));

function outcome(instance, call) {
  let result;
  try { result = call(); } catch (error) {
    if (error !== RAISED) throw error;
    result = 'raised';
  }
  if (verify) assert.equal(instance.exports[verify](), 1);
  const globals = Object.entries(instance.exports)
    .filter(([name, value]) => value instanceof WebAssembly.Global && globalNames.has(name))
    .map(([name, { value }]) => [name, value]);
  return { result, globals: Object.fromEntries(globals) };
}
const original = load('./original.wasm');
const globalNames = new Set(WebAssembly.Module.exports(original)
  .filter(({ kind }) => kind === 'global').map(({ name }) => name));

/** The program before instrumentation, whose forks return `results`. */
function reference(call, results) {
  const token = {};
  const pages = wide ? 4n : 4;
  let forks = 0;
  const { exports } = new WebAssembly.Instance(original, {
    env: { memory: new WebAssembly.Memory({ initial: pages, address: wide ? 'i64' : 'i32' }) },
    h: {
      ...hostImports(token),
      fork: () => results(forks++),
      same: (left, right) => Number(left === right),
    },
  });
  const instance = { exports };
  if (prepare) exports[prepare](token);
  return { ...outcome(instance, () => exports[root](...bind(call, token))), forks };
}

function createHost() {
  return createForkHost(wide, {
    bind(imports, state) {
      state.token = {};
      Object.assign(imports.h, hostImports(state.token));
    },
  });
}
const results = fork => 13 + fork;

for (const call of runs) {
  const expected = reference(call, results);
  assert(expected.forks > 0);
  const start = (host, forks) => {
    const run = host.instantiate();
    run.instance.exports.wpk_fork_module_bootstrap();
    if (prepare) run.instance.exports[prepare](run.state.token);
    run.state.results = forks;
    run.start = () => run.instance.exports[root](...bind(call, run.state.token));
    return run;
  };
  const check = (run, resumed, wanted, context) => {
    const { forks: _, ...rest } = wanted;
    assert.deepEqual(outcome(run.instance, resumed), rest, context);
    assert.equal(run.instance.exports.wpk_fork_state(), 0, context);
    assert.equal(run.state.forks, run.state.results.length, context);
    run.assertReleased();
  };
  const all = Array.from({ length: expected.forks }, (_, fork) => results(fork));
  {
    const run = start(createHost(), all);
    check(run, run.start, expected, 'without a capture');
  }
  for (let fork = 0; fork < expected.forks; fork++) {
    const context = `${JSON.stringify(call)}, fork ${fork}`;
    const host = createHost();
    const parent = start(host, [...all.slice(0, fork), CAPTURE]);
    const frames = host.capture(parent, parent.start);
    let forkStackPointer = parent.state.forkStackPointer;
    // Resume in a child, which captures again at the next fork.
    let saved = { parent, frames, fork };
    while (saved) {
      const next = saved.fork + 1;
      const again = saved.fork === fork && next < expected.forks;
      const child = host.forkChild(saved.parent, (_, run) => run.state.token);
      child.state.results = again ? [CAPTURE] : all.slice(next);
      if (child.instance.exports.sp) {
        assert.equal(Number(child.instance.exports.sp.value), forkStackPointer, context);
      }
      const resumed = host.resumeCode(child.instance, saved.frames, all[saved.fork]);
      if (again) {
        const inner = host.capture(child, resumed);
        forkStackPointer = child.state.forkStackPointer;
        saved = { parent: child, frames: inner, fork: next };
      } else {
        check(child, resumed, expected, `${context}, from fork ${saved.fork}`);
        saved = undefined;
      }
    }
    // The fork fails at each of its frames, and the parent goes on.
    const failed = reference(call, at => (at === fork ? -1 : results(at)));
    for (let frame = 1; frame <= frames.length; frame++) {
      const run = start(createHost(), all.with(fork, CAPTURE));
      run.state.exhaustedAt = frame;
      assert.equal(failed.forks, expected.forks);
      check(run, run.start, failed, `${context}, storage for ${frame} frames`);
    }
  }
}
