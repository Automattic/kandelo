/**
 * What libc's loader (libc/glue/dlopen.c) reads about a library: its counts,
 * dependency names, import rows and symbol index.
 *
 * WHY TypeScript: the host's module loader answers this from the module it
 * holds, on both JavaScript hosts.
 */
import {
  LOADER_ACTIVATION_FUNCTION_PREFIX,
  LOADER_ACTIVATION_FUNCTIONS,
  LOADER_BIND_DATA,
  LOADER_BIND_DIRECT,
  LOADER_BIND_FUNCTION_POINTER,
  LOADER_BIND_WEAK,
  LOADER_DATA,
  LOADER_MAX_IMPORTS,
  LOADER_PROGRAM_EXPORTS,
} from "./generated/program-extensions";
import type { DylinkMetadata } from "./dylink";
import { isProvidedImportModule, type LoaderVersion } from "./program-extensions";

export interface GuestBindingImport {
  readonly module: string;
  readonly name: string;
  readonly kind: number;
}

/**
 * The imports a side module takes from its program: the loader binding
 * rule `loader_v1::program_binding`, or under v2 `loader_v2::
 * program_binding` (crates/program-abi), whose name lists are generated
 * here. v2 adds every function import from a module other than `env`,
 * `GOT.*` and the `kandelo.` extensions the host supplies itself
 * (`loader_v2::is_provided_module`), such as N-API's `napi`. The build's
 * export check calls the same rule, so a program that passes it binds
 * every row this answers. INSPECT and the binding vector use this one
 * list, so their positions match.
 */
export function guestBindingImports(
  imports: readonly WebAssembly.ModuleImportDescriptor[],
  loaderVersion: LoaderVersion | undefined,
): GuestBindingImport[] {
  const bindings: GuestBindingImport[] = [];
  for (const { module, name, kind } of imports) {
    if (module === "env" && kind === "function" &&
        !(LOADER_ACTIVATION_FUNCTIONS as readonly string[]).includes(name) &&
        !name.startsWith(LOADER_ACTIVATION_FUNCTION_PREFIX) &&
        !(LOADER_PROGRAM_EXPORTS as readonly string[]).includes(name)) {
      bindings.push({ module, name, kind: LOADER_BIND_DIRECT });
    } else if (module === "GOT.func" && kind === "global") {
      bindings.push({ module, name, kind: LOADER_BIND_FUNCTION_POINTER });
    } else if (module === "GOT.mem" && kind === "global" &&
               !(LOADER_DATA as readonly string[]).includes(name)) {
      bindings.push({ module, name, kind: LOADER_BIND_DATA });
    } else if (loaderVersion !== 1 && kind === "function" && isProvidedImportModule(module)) {
      bindings.push({ module, name, kind: LOADER_BIND_DIRECT });
    }
  }
  return bindings;
}

/** The metadata of a library, or undefined when it imports too much. */
export function encodeLibraryMetadata(
  metadata: DylinkMetadata,
  imports: readonly WebAssembly.ModuleImportDescriptor[],
  symtab: Uint8Array,
  loaderVersion: LoaderVersion | undefined,
): Uint8Array<ArrayBuffer> | undefined {
  const encoder = new TextEncoder();
  // A v2 row is the kind, the import module, then the name; a v1 row
  // has no module (libc/glue/dlopen.c, bind_imports).
  const rows = guestBindingImports(imports, loaderVersion).map(({ module, name, kind }) => ({
    module: loaderVersion !== 1 ? encoder.encode(module) : undefined,
    name: encoder.encode(name),
    kind: metadata.weakImports.has(name) ? kind | LOADER_BIND_WEAK : kind,
  }));
  if (rows.length > LOADER_MAX_IMPORTS) return undefined;
  const dependencies = metadata.neededDynlibs.map(name => encoder.encode(name));
  const encoded = new Uint8Array(12
    + rows.reduce((size, { module, name }) =>
      size + 8 + name.length + 1 + (module ? 4 + module.length + 1 : 0), 0)
    + dependencies.reduce((size, name) => size + 4 + name.length + 1, 0) + symtab.byteLength);
  const view = new DataView(encoded.buffer);
  view.setUint32(0, rows.length, true);
  view.setUint32(4, symtab.byteLength, true);
  view.setUint32(8, dependencies.length, true);
  let offset = 12;
  const writeName = (name: Uint8Array): void => {
    view.setUint32(offset, name.length + 1, true);
    encoded.set(name, offset + 4);
    // The zero after it is there already.
    offset += 4 + name.length + 1;
  };
  for (const dependency of dependencies) writeName(dependency);
  for (const { module, name, kind } of rows) {
    view.setUint32(offset, kind, true);
    offset += 4;
    if (module) writeName(module);
    writeName(name);
  }
  encoded.set(symtab, offset);
  return encoded;
}
