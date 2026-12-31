// Loaded into every thread of a test's process (`--require`). When the test
// makes the file `<KANDELO_TEST_STEPS>/<step>`, the first Worker that comes to
// this step removes it, says so and stands still, and the thread that made the
// Worker ends it with Node's `terminate()`, as if the engine had taken it away.
//
// WHY JavaScript: it changes the `Worker` that Node gives to the host's code.
const { existsSync, unlinkSync } = require("node:fs");
const { syncBuiltinESMExports } = require("node:module");
const threads = require("node:worker_threads");

const steps = process.env.KANDELO_TEST_STEPS;
const RealWorker = threads.Worker;
const made = [];
const channel = new threads.BroadcastChannel("kandelo-test-steps");
channel.unref();

threads.Worker = class extends RealWorker {
  constructor(...how) {
    super(...how);
    made.push(this);
  }
};
syncBuiltinESMExports();
channel.onmessage = ({ data }) => {
  const worker = made.find(({ threadId }) => threadId === data);
  if (worker) void RealWorker.prototype.terminate.call(worker);
};

function at(step) {
  if (!existsSync(`${steps}/${step}`)) return;
  try {
    unlinkSync(`${steps}/${step}`);
  } catch {
    return; // Another Worker was first.
  }
  channel.postMessage(threads.threadId);
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
}

if (!threads.isMainThread) {
  let program = false;
  const isProgram = (module) => {
    const its = module instanceof WebAssembly.Module
      && WebAssembly.Module.exports(module).some(({ name }) => name === "_start");
    program ||= its;
    return its;
  };
  const { Instance, instantiate } = WebAssembly;
  WebAssembly.Instance = new Proxy(Instance, {
    construct(target, how) {
      const its = isProgram(how[0]);
      if (its) at("before-instance");
      const instance = Reflect.construct(target, how);
      if (its) at("after-instance");
      return instance;
    },
  });
  WebAssembly.instantiate = async (module, imports) => {
    const its = isProgram(module);
    if (its) at("before-instance");
    const instance = await instantiate(module, imports);
    if (its) at("after-instance");
    return instance;
  };
  // Its supervisor asks for a program's life lock, too, but made the Worker.
  const { request } = navigator.locks.constructor.prototype;
  navigator.locks.constructor.prototype.request = function (name, ...how) {
    if (made.length === 0 && String(name).startsWith("kandelo-worker-life:")) at("begins");
    return request.call(this, name, ...how);
  };
  const { postMessage } = threads.MessagePort.prototype;
  threads.MessagePort.prototype.postMessage = function (message, transfer) {
    if (typeof message?.type === "string" && (program || made.length === 0)) at(message.type);
    return postMessage.call(this, message, transfer);
  };
}
