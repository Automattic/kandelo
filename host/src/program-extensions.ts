/** Import namespaces are required interfaces, not optional metadata to ignore. */
import { wasmModuleImports } from "./wasm-module-reflection";
import {
  KGPU2_IMPORT,
  KGPU2_MODULE,
  ABI56_LOADER_IMPORTS,
  KLOG_IMPORT,
  KLOG_MODULE,
  LOADER_IMPORT,
  LOADER_MODULE,
  PSYNC_IMPORT,
  PSYNC_MODULE,
  RESERVED_MODULE_PREFIX,
  SIGNAL_SAFEPOINT_IMPORT,
  SIGNAL_SAFEPOINT_MODULE,
  STACK_IMPORT,
  STACK_MODULE,
  STACK_FAULT_IMPORT,
  STACK_FAULT_MODULE,
  STAT_CACHE_IMPORT,
  STAT_CACHE_MODULE,
  MEMORY_GROUP_MODULE,
  MEMORY_GROUP_IMPORT,
  MEMORY_GROUP_GROWTH_MODULE,
  MEMORY_GROUP_GROWTH_IMPORT,
  MEMORY_GROUP_COW_MODULE,
  MEMORY_GROUP_COW_IMPORT,
} from "./generated/program-extensions";

interface Import { readonly module: string; readonly name: string; readonly kind: string }
interface FunctionImport {
  readonly module: string; readonly name: string;
  readonly signature: { readonly params: readonly number[]; readonly results: readonly number[] };
}
/** Each implemented extension module and its single `(pointer, i32, i32) -> i32` import. */
const EXTENSION_IMPORTS: ReadonlyMap<string, string> = new Map([
  [STACK_MODULE, STACK_IMPORT],
  [KLOG_MODULE, KLOG_IMPORT],
  [KGPU2_MODULE, KGPU2_IMPORT],
  [LOADER_MODULE, LOADER_IMPORT],
  [STAT_CACHE_MODULE, STAT_CACHE_IMPORT],
  [PSYNC_MODULE, PSYNC_IMPORT],
  [STACK_FAULT_MODULE, STACK_FAULT_IMPORT],
  [SIGNAL_SAFEPOINT_MODULE, SIGNAL_SAFEPOINT_IMPORT],
]);
/** The grouped SDK's kernel requests: one `(i32) -> i32` function per module. */
const GROUPED_KERNEL_IMPORTS: ReadonlyMap<string, string> = new Map([
  [MEMORY_GROUP_GROWTH_MODULE, MEMORY_GROUP_GROWTH_IMPORT],
  [MEMORY_GROUP_COW_MODULE, MEMORY_GROUP_COW_IMPORT],
]);
const EXTENSION_IMPORT_NAMES: ReadonlySet<string> = new Set([...EXTENSION_IMPORTS.values(), ...GROUPED_KERNEL_IMPORTS.values()]);
const implemented = new Set<string>(EXTENSION_IMPORTS.keys());

/** Artifact policy for the explicitly selected shared-memory backend. */
export const GROUPED_WORKER_EXTENSIONS: ReadonlySet<string> = new Set([
  ...implemented, MEMORY_GROUP_MODULE, ...GROUPED_KERNEL_IMPORTS.keys(),
]);

/** Whether an import names an extension function, from any module. */
export function isProgramExtensionImportName(name: string): boolean {
  return EXTENSION_IMPORT_NAMES.has(name);
}

/** Inspect the exact compiled module after the normal signature policy. */
export function moduleDeclaresPsync(module: WebAssembly.Module): boolean {
  return wasmModuleImports(module).some((entry) =>
    entry.module === PSYNC_MODULE && entry.name === PSYNC_IMPORT && entry.kind === "function");
}

export function moduleDeclaresSignalSafepoint(module: WebAssembly.Module): boolean {
  return WebAssembly.Module.imports(module).some((entry) =>
    entry.module === SIGNAL_SAFEPOINT_MODULE && entry.name === SIGNAL_SAFEPOINT_IMPORT && entry.kind === "function");
}

export function describeProgramExtensionFailures(
  imports: readonly Import[],
  functions: readonly FunctionImport[],
  memoryPointerWidths: readonly number[],
  supported: ReadonlySet<string> = implemented,
): string[] {
  const failures: string[] = [];
  if (functions.some(entry => entry.module === LOADER_MODULE) &&
      functions.some(({ module, name }) =>
        module === "env" && (ABI56_LOADER_IMPORTS as readonly string[]).includes(name))) {
    failures.push("artifact mixes the ABI-56 loader with the process-owned loader");
  }

  for (const entry of imports) {
    if (entry.module === MEMORY_GROUP_MODULE && supported.has(MEMORY_GROUP_MODULE)) {
      if (entry.name !== MEMORY_GROUP_IMPORT || entry.kind !== "memory"
          || memoryPointerWidths.length !== 1 || memoryPointerWidths[0] !== 4) {
        failures.push(`incompatible grouped memory import ${entry.module}.${entry.name}`);
      }
      continue;
    }
    const kernelImport = GROUPED_KERNEL_IMPORTS.get(entry.module);
    if (kernelImport !== undefined && supported.has(entry.module)) {
      const matches = functions.filter(candidate => candidate.module === entry.module && candidate.name === entry.name);
      if (entry.name !== kernelImport || entry.kind !== 'function'
          || memoryPointerWidths.length !== 1 || memoryPointerWidths[0] !== 4 || matches.length !== 1
          || matches.some(({ signature }) => signature.params.length !== 1 || signature.params[0] !== 0x7f
            || signature.results.length !== 1 || signature.results[0] !== 0x7f)) {
        failures.push(`incompatible grouped kernel import ${entry.module}.${entry.name}`);
      }
      continue;
    }
    if (!entry.module.startsWith(RESERVED_MODULE_PREFIX) && !EXTENSION_IMPORT_NAMES.has(entry.name)) continue;
    const identity = `${entry.module}.${entry.name}`;
    const expectedName = EXTENSION_IMPORTS.get(entry.module);
    if (expectedName === undefined || !supported.has(entry.module)) {
      failures.push(`unsupported required program extension ${identity}`);
      continue;
    }
    if (entry.name !== expectedName || entry.kind !== "function") {
      failures.push(`unsupported import in program extension ${identity} (${entry.kind})`);
      continue;
    }
    const width = memoryPointerWidths[0];
    if (memoryPointerWidths.length !== 1 || (width !== 4 && width !== 8)) {
      failures.push(`${identity} requires one process memory`);
      continue;
    }
    const expected = [width === 8 ? 0x7e : 0x7f, 0x7f, 0x7f];
    const matches = functions.filter(candidate => candidate.module === entry.module && candidate.name === entry.name);
    if (matches.length === 0 || matches.some(({ signature }) => signature.params.length !== expected.length || signature.params.some((type, index) => type !== expected[index]) || signature.results.length !== 1 || signature.results[0] !== 0x7f)) {
      failures.push(`${identity} has an incompatible function signature`);
    }
  }
  return failures;
}
