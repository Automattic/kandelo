import { bindProgramFacts, type ProgramFacts } from "../../src/program-facts";

const KINDS = ["function", "table", "memory", "global", "tag"];

/**
 * Facts of a program that a test builds by hand and starts without a kernel,
 * whose reader would answer (host/src/program-facts.ts). It neither forks nor
 * loads libraries, so nothing asks for the types of its functions.
 */
export function plainProgramFacts(module: WebAssembly.Module, more: Partial<ProgramFacts> = {}): SharedArrayBuffer {
  const imports = WebAssembly.Module.imports(module)
    .map(({ module, name, kind }) => [module, name, KINDS.indexOf(kind)] as const);
  const text = new TextEncoder().encode(JSON.stringify({
    ptrWidth: 4, abi: null, failures: [], abiMarkerMissing: false, contractMissing: false, grouped: false,
    canFork: false, loader: null, resumesContinuationsAlone: false, suspendsContinuations: false, linked: [], runPath: [],
    imports, signatures: [[[], []]], functions: imports.filter(([, , kind]) => kind === 0).map(() => 0),
    resumesOnDemand: false, boundaries: [], libraryRole: 0, refusesLibraries: false, libraryContract: null,
    ...more,
  }));
  const shared = new SharedArrayBuffer(text.byteLength);
  new Uint8Array(shared).set(text);
  return shared;
}

/** Give `module` such facts, as a kernel worker does when it compiles one. */
export function bindPlainProgramFacts(module: WebAssembly.Module): WebAssembly.Module {
  bindProgramFacts(module, plainProgramFacts(module));
  return module;
}
