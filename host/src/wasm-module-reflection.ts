import type { ProgramBytes } from "./program-bytes";
import {
  type DecodedWasmExportDescriptor,
  type DecodedWasmImportDescriptor,
  readWasmExportDescriptors,
  readWasmImportDescriptors,
} from "./constants";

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
 * Bind one compiled module to the exact bytes from which the host created it.
 *
 * WHY: [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
 * (Safari 27.2's framework, Playwright WebKit 26.5) compiles a module that
 * imports or exports a table of anyref or exnref, then throws from
 * `WebAssembly.Module.imports()`/`exports()` instead of returning its
 * name/kind descriptors. Every fork artifact imports the anyref table
 * `env.__wpk_fork_ref_gc_transit`. Kandelo already parses and validates
 * these bytes before admission, so retain that exact ordered reflection
 * alongside the module rather than making browser behavior depend on the
 * engine's reflection.
 */
export function registerWasmModuleReflection(
  module: WebAssembly.Module,
  bytes: ProgramBytes | Uint8Array,
): void {
  const exactBytes = bytes instanceof Uint8Array
    ? bytes.buffer.slice(
        bytes.byteOffset,
        bytes.byteOffset + bytes.byteLength,
      ) as ArrayBuffer
    : bytes;
  const reflection = {
    imports: Object.freeze(
      readWasmImportDescriptors(exactBytes).map((descriptor) =>
        Object.freeze({ ...descriptor })
      ),
    ),
    exports: Object.freeze(
      readWasmExportDescriptors(exactBytes).map((descriptor) =>
        Object.freeze({ ...descriptor })
      ),
    ),
  };
  registeredReflection.set(module, () => reflection);
}

/** Bind reflection that `reflection` decodes from the module's exact bytes. */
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
