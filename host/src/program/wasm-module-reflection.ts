import type { DecodedWasmExportDescriptor, DecodedWasmImportDescriptor } from "../shared/constants";

interface RegisteredModuleReflection {
  readonly imports: readonly DecodedWasmImportDescriptor[];
  /** Without this, the engine is asked. */
  readonly exports?: readonly DecodedWasmExportDescriptor[];
}

const registeredReflection = new WeakMap<
  WebAssembly.Module,
  () => RegisteredModuleReflection
>();

/**
 * Bind to one compiled module what the reader of Wasm files says of its bytes.
 * `reflection` decodes it when it is asked for.
 *
 * WHY: [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
 * (Safari 27.2's framework, Playwright WebKit 26.5) compiles a module that
 * imports or exports a table of anyref or exnref, then throws from
 * `WebAssembly.Module.imports()`/`exports()` instead of returning its
 * name/kind descriptors. Every fork artifact imports the anyref table
 * `env.__wpk_fork_ref_gc_transit`. Kandelo reads these bytes in any case, so
 * it does not depend on the engine's reflection.
 */
export function registerDecodedWasmModuleReflection(
  module: WebAssembly.Module,
  reflection: () => RegisteredModuleReflection,
): void {
  registeredReflection.set(module, reflection);
}

export function wasmModuleImports(
  module: WebAssembly.Module,
): readonly DecodedWasmImportDescriptor[] {
  return registeredReflection.get(module)?.().imports
    ?? (WebAssembly.Module.imports(module) as
      readonly DecodedWasmImportDescriptor[]);
}

export function wasmModuleExports(
  module: WebAssembly.Module,
): readonly DecodedWasmExportDescriptor[] {
  return registeredReflection.get(module)?.().exports
    ?? (WebAssembly.Module.exports(module) as
      readonly DecodedWasmExportDescriptor[]);
}
