import type { KernelInstance } from "../../src/kernel/instance";

export interface TestEngine {
  readonly compile?: (bytes: BufferSource) => Promise<WebAssembly.Module>;
  readonly instantiate: (module: WebAssembly.Module, imports: WebAssembly.Imports) => Promise<WebAssembly.Instance>;
}

/** Start `kernel` with `engine` in the place of the real one, which `engine`
 * can still use until this call is over. */
export async function initWithEngine(kernel: KernelInstance, bytes: BufferSource, engine: TestEngine): Promise<void> {
  const real = { compile: WebAssembly.compile, instantiate: WebAssembly.instantiate };
  Object.assign(WebAssembly, {
    compile: engine.compile ?? real.compile,
    instantiate: (module: WebAssembly.Module, imports: WebAssembly.Imports) => {
      // What the engine itself calls is the real one.
      WebAssembly.instantiate = real.instantiate;
      return engine.instantiate(module, imports);
    },
  });
  try { await kernel.init(bytes); } finally { Object.assign(WebAssembly, real); }
}
