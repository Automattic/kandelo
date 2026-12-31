import type { DecodedWasmExportDescriptor, DecodedWasmImportDescriptor } from "../shared/constants";

interface RegisteredModuleReflection {
  readonly imports: readonly DecodedWasmImportDescriptor[];
  /** Without this, the engine is asked. */
  readonly exports?: readonly DecodedWasmExportDescriptor[];
}

/** What was read of a module, and the function that decodes it. */
interface Registration<Encoded extends object = any> {
  readonly encoded: Encoded;
  readonly decode: (encoded: Encoded) => RegisteredModuleReflection;
}

const registrations = new WeakMap<WebAssembly.Module, Registration>();

const reflectionOf = (module: WebAssembly.Module): RegisteredModuleReflection | undefined => {
  const registration = registrations.get(module);
  return registration?.decode(registration.encoded);
};

/**
 * Bind to one compiled module what the reader of Wasm files says of its bytes.
 * `decode` is called with `encoded` when it is asked for.
 *
 * WHY not one closure that has `encoded`: this lives as long as the module, for
 * a library as long as the Worker, and an engine keeps all of the scope that a
 * closure was made in. Made in the loader, it kept the program's exports. On
 * WebKit a Worker ends only once its instances are collected
 * (program/wasm-instance-retention.ts), so none that loaded a library ever
 * ended, and `fork` failed with ENOMEM after about thirty of them. A function
 * of its own for the closure is not enough: the bundler moves one that is
 * called from a single place into its caller. So `decode` is a function of its
 * module, and makes no reference to the caller.
 *
 * WHY: [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
 * (Safari 27.2's framework, Playwright WebKit 26.5) compiles a module that
 * imports or exports a table of anyref or exnref, then throws from
 * `WebAssembly.Module.imports()`/`exports()` instead of returning its
 * name/kind descriptors. Every fork artifact imports the anyref table
 * `env.__wpk_fork_ref_gc_transit`. Kandelo reads these bytes in any case, so
 * it does not depend on the engine's reflection.
 */
export function registerDecodedWasmModuleReflection<Encoded extends object>(
  module: WebAssembly.Module, encoded: Encoded, decode: (encoded: Encoded) => RegisteredModuleReflection,
): void {
  registrations.set(module, { encoded, decode });
}

export function wasmModuleImports(
  module: WebAssembly.Module,
): readonly DecodedWasmImportDescriptor[] {
  return reflectionOf(module)?.imports
    ?? (WebAssembly.Module.imports(module) as
      readonly DecodedWasmImportDescriptor[]);
}

export function wasmModuleExports(
  module: WebAssembly.Module,
): readonly DecodedWasmExportDescriptor[] {
  return reflectionOf(module)?.exports
    ?? (WebAssembly.Module.exports(module) as
      readonly DecodedWasmExportDescriptor[]);
}
