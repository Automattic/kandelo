function buildTrap(): () => never {
  // (module (func (export "trap") unreachable))
  const bytes = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
    0x03, 0x02, 0x01, 0x00,
    0x07, 0x08, 0x01, 0x04, 0x74, 0x72, 0x61, 0x70, 0x00, 0x00,
    0x0a, 0x05, 0x01, 0x03, 0x00, 0x00, 0x0b,
  ]);
  const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes));
  const trap = instance.exports.trap;
  if (typeof trap !== "function") throw new Error("failed to make the trap of a process Worker");
  return (): never => {
    trap();
    throw new Error("the trap of a process Worker returned");
  };
}

// A trap must originate inside Wasm. Throwing a RuntimeError from JavaScript
// creates an exception that a guest's `catch (...)` or `noexcept` can catch.
export const trapProcessWorker = buildTrap();
