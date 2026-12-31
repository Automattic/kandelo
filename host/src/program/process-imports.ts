import { isSyscallSubmitModuleExport } from "./syscall-submit";
import { isForkExceptionReraiseImport } from "./fork-exception-provider";
import { trapProcessWorker } from "./process-trap";
import {
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
  FORK_TABLES_MODULE,
} from "../generated/program-extensions";
import {
  type WasmFunctionImportType,
  type WasmFunctionSignature,
  type WasmValueType,
} from "../shared/constants";

/** Whether JavaScript cannot take or return a value of this type. Such values
 * stay valid on a direct import of one Wasm function into another. */
function requiresDirectWasmBoundary(type: WasmValueType): boolean {
  if (
    type.code === 0x7b // v128
    || type.code === 0x69 // exnref
    || type.code === 0x74 // noexnref
    || type.code === 0x68 // contref
    || type.code === 0x75 // nocontref
  ) {
    return true;
  }
  return (
    (type.code === 0x62 || type.code === 0x63 || type.code === 0x64)
    && (
      type.heapType === -23 // exn
      || type.heapType === -12 // noexn
      || type.heapType === -24 // cont
      || type.heapType === -11 // nocont
    )
  );
}

function signatureRequiresDirectWasmBoundary(signature: WasmFunctionSignature): boolean {
  return signature.paramTypes.some(requiresDirectWasmBoundary)
    || signature.resultTypes.some(requiresDirectWasmBoundary);
}

/**
 * What a program that can fork imports instead of `implementation`: the same
 * function, except that a trap in Wasm that it calls stays a trap.
 *
 * A nested trap reaches the JavaScript frame as a RuntimeError. Throwing that
 * object on into the program would make it an exception that the program can
 * catch.
 */
export function routeFunctionImport(
  imported: WasmFunctionImportType,
  implementation: CallableFunction,
): CallableFunction {
  if (imported.module === "env" && isForkExceptionReraiseImport(imported.name)) {
    // The broker handles lookup failures itself. What these imports throw is
    // an exception of the program, which it must catch again.
    return implementation;
  }
  if (
    imported.module === FORK_TABLES_MODULE
    && (
      imported.name === FORK_TABLES_GC_TRANSIT_GET
      || imported.name === FORK_TABLES_GC_TRANSIT_SET
    )
  ) {
    // WHY: these are the fixed transit provider's own Wasm functions, the
    // `kandelo.fork-tables.v1` form of the ABI-56 imported transit table.
    // A JavaScript wrapper would move every GC reference across the
    // embedding boundary, which the table form never did. They run no host
    // code.
    return implementation;
  }
  if (isSyscallSubmitModuleExport(implementation)) {
    // WHY: as for the transit functions above. The syscall submit module
    // (host/src/program/syscall-submit.ts) is Wasm that runs no host code, and it
    // carries every syscall: a wrapper would put JavaScript on that path.
    // A grouped program's reaches host code only for the channel, behind
    // the grouped import guard.
    return implementation;
  }
  // WHY: a wrapper is a JavaScript function, and JavaScript refuses v128,
  // exnref and continuation references.
  if (signatureRequiresDirectWasmBoundary(imported.signature)) return implementation;
  return function (this: unknown, ...args: unknown[]): unknown {
    try {
      return Reflect.apply(implementation, this, args);
    } catch (thrown) {
      if (thrown instanceof WebAssembly.RuntimeError) return trapProcessWorker();
      throw thrown;
    }
  };
}

/**
 * Route every function in a conventional import object. `functionImports` are
 * the program's, from the policy check of its bytes if that read them: reading
 * them again parses the whole program. The dynamic linker calls
 * routeFunctionImport as it resolves each import.
 */
export function routeImportObject(
  functionImports: readonly WasmFunctionImportType[],
  imports: WebAssembly.Imports,
): WebAssembly.Imports {
  const routed: WebAssembly.Imports = { ...imports };
  const modules = new Map<string, Record<string, WebAssembly.ImportValue>>();
  for (const imported of functionImports) {
    const original = imports[imported.module] as Record<string, WebAssembly.ImportValue> | undefined;
    if (!original) continue;
    let module = modules.get(imported.module);
    if (!module) {
      modules.set(imported.module, module = { ...original });
      routed[imported.module] = module;
    }
    const implementation = original[imported.name];
    if (typeof implementation !== "function") continue;
    module[imported.name] = routeFunctionImport(imported, implementation) as WebAssembly.ImportValue;
  }
  return routed;
}
