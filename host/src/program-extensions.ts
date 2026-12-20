/** Import namespaces are required interfaces, not optional metadata to ignore. */
import { wasmModuleImports } from "./wasm-module-reflection";
import {
  CLOCK_IMPORT,
  CLOCK_MODULE,
  KGPU2_IMPORT,
  KGPU2_MODULE,
  ABI56_LOADER_IMPORTS,
  KLOG_IMPORT,
  KLOG_MODULE,
  MEMGROUP_IMPORT,
  MEMGROUP_MODULE,
  LOADER_IMPORT,
  LOADER_MODULE,
  LOADER2_IMPORT,
  LOADER2_MODULE,
  LOADER2_PROGRAM_MODULE,
  LOADER2_RELOCATION_MODULE_PREFIX,
  PSYNC_IMPORT,
  PSYNC_MODULE,
  RESERVED_MODULE_PREFIX,
  STACK_IMPORT,
  STACK_MODULE,
  STACK2_IMPORT,
  STACK2_MODULE,
  STACK_FAULT_IMPORT,
  STACK_FAULT_MODULE,
  STAT_CACHE_IMPORT,
  STAT_CACHE_MODULE,
  SYSCALL_SUBMIT_IMPORT,
  SYSCALL_SUBMIT_MODULE,
  SYSCALL_SUBMIT2_IMPORT,
  SYSCALL_SUBMIT2_MODULE,
  MEMORY_GROUP_MODULE,
  MEMORY_GROUP_IMPORT,
  MEMORY_GROUP_GROWTH_MODULE,
  MEMORY_GROUP_GROWTH_IMPORT,
  FORK_TABLES_FUNCTIONS,
  FORK_TABLES_MODULE,
} from "./generated/program-extensions";

interface Import { readonly module: string; readonly name: string; readonly kind: string }
interface ValueType { readonly code: number; readonly heapType?: number; readonly shared: boolean }
interface FunctionImport {
  readonly module: string; readonly name: string;
  readonly signature: {
    readonly params: readonly number[]; readonly results: readonly number[];
    readonly paramTypes?: readonly ValueType[]; readonly resultTypes?: readonly ValueType[];
  };
}
/** Each implemented extension module and its single `(pointer, i32, i32) -> i32` import. */
const EXTENSION_IMPORTS: ReadonlyMap<string, string> = new Map([
  [STACK_MODULE, STACK_IMPORT],
  [STACK2_MODULE, STACK2_IMPORT],
  [KLOG_MODULE, KLOG_IMPORT],
  [KGPU2_MODULE, KGPU2_IMPORT],
  [LOADER_MODULE, LOADER_IMPORT],
  [LOADER2_MODULE, LOADER2_IMPORT],
  [STAT_CACHE_MODULE, STAT_CACHE_IMPORT],
  [PSYNC_MODULE, PSYNC_IMPORT],
  [STACK_FAULT_MODULE, STACK_FAULT_IMPORT],
  [CLOCK_MODULE, CLOCK_IMPORT],
  [MEMGROUP_MODULE, MEMGROUP_IMPORT],
  [SYSCALL_SUBMIT_MODULE, SYSCALL_SUBMIT_IMPORT],
  [SYSCALL_SUBMIT2_MODULE, SYSCALL_SUBMIT2_IMPORT],
]);
const FORK_TABLES_SIGNATURES: ReadonlyMap<string, (typeof FORK_TABLES_FUNCTIONS)[number]> =
  new Map(FORK_TABLES_FUNCTIONS.map((entry) => [entry.name, entry]));
/** The ABI-56 `env` imports that `kandelo.fork-tables.v1` replaces. */
const ABI56_FORK_TABLE_IMPORTS: ReadonlySet<string> = new Set([
  "__wpk_fork_resume_table", "__wpk_fork_resume_peek", "__wpk_fork_ref_gc_transit",
]);
const EXTENSION_IMPORT_NAMES: ReadonlySet<string> = new Set([
  ...EXTENSION_IMPORTS.values(), MEMORY_GROUP_GROWTH_IMPORT, ...FORK_TABLES_SIGNATURES.keys(),
]);
const implemented = new Set<string>([...EXTENSION_IMPORTS.keys(), FORK_TABLES_MODULE]);

/** Nullable abstract `any`, in either binary spelling. */
function isAnyref(type: ValueType | undefined, code: number | undefined): boolean {
  if (type === undefined) return code === 0x6e;
  return !type.shared && (type.code === 0x6e || (type.code === 0x63 && type.heapType === -0x12));
}

function matchesForkTablesSignature(
  actual: FunctionImport["signature"],
  expected: (typeof FORK_TABLES_FUNCTIONS)[number],
): boolean {
  const same = (
    codes: readonly number[],
    types: readonly ValueType[] | undefined,
    wanted: readonly number[],
  ) => codes.length === wanted.length && wanted.every((code, index) =>
    code === 0x6e ? isAnyref(types?.[index], codes[index]) : codes[index] === code);
  return same(actual.params, actual.paramTypes, expected.params)
    && same(actual.results, actual.resultTypes, expected.results);
}

/** Artifact policy for the explicitly selected shared-memory backend. */
export const GROUPED_WORKER_EXTENSIONS: ReadonlySet<string> = new Set([
  ...implemented, MEMORY_GROUP_MODULE, MEMORY_GROUP_GROWTH_MODULE,
]);

/** Whether an import names an extension function, from any module. */
export function isProgramExtensionImportName(name: string): boolean {
  return EXTENSION_IMPORT_NAMES.has(name);
}

/**
 * Whether a side module's function imports from `module` bind through
 * loader v2 rows: not `env`, not a `GOT.` relocation module and not a
 * `kandelo.` extension the host supplies. Mirrors
 * `loader_v2::is_provided_module` in crates/program-abi.
 */
export function isProvidedImportModule(module: string): boolean {
  return module !== LOADER2_PROGRAM_MODULE
    && !module.startsWith(LOADER2_RELOCATION_MODULE_PREFIX)
    && !module.startsWith(RESERVED_MODULE_PREFIX);
}

/**
 * The process-owned loader version a program imports: 2 for
 * `kandelo.loader.v2`, 1 for `kandelo.loader.v1`, or undefined when it
 * imports neither. Admission refuses a program that imports both.
 */
export function programLoaderVersion(module: WebAssembly.Module): 1 | 2 | undefined {
  for (const entry of wasmModuleImports(module)) {
    if (entry.kind !== "function") continue;
    if (entry.module === LOADER2_MODULE && entry.name === LOADER2_IMPORT) return 2;
    if (entry.module === LOADER_MODULE && entry.name === LOADER_IMPORT) return 1;
  }
  return undefined;
}

/** Inspect the exact compiled module after the normal signature policy. */
export function moduleDeclaresPsync(module: WebAssembly.Module): boolean {
  return wasmModuleImports(module).some((entry) =>
    entry.module === PSYNC_MODULE && entry.name === PSYNC_IMPORT && entry.kind === "function");
}

export function describeProgramExtensionFailures(
  imports: readonly Import[],
  functions: readonly FunctionImport[],
  memoryPointerWidths: readonly number[],
  supported: ReadonlySet<string> = implemented,
): string[] {
  const failures: string[] = [];
  const importsModule = (module: string) => functions.some(entry => entry.module === module);
  if ((importsModule(LOADER_MODULE) || importsModule(LOADER2_MODULE)) &&
      functions.some(({ module, name }) =>
        module === "env" && (ABI56_LOADER_IMPORTS as readonly string[]).includes(name))) {
    failures.push("artifact mixes the ABI-56 loader with the process-owned loader");
  }
  // Mirrors crates/wasm-artifact: one loader version decides how every
  // mapped side module binds (by export name in v1, by table slot in v2).
  if (importsModule(LOADER_MODULE) && importsModule(LOADER2_MODULE)) {
    failures.push(`artifact mixes ${LOADER_MODULE} with ${LOADER2_MODULE}`);
  }

  if (supported.has(FORK_TABLES_MODULE)
      && imports.some((entry) => entry.module === FORK_TABLES_MODULE)
      && imports.some((entry) => entry.module === "env" && ABI56_FORK_TABLE_IMPORTS.has(entry.name))) {
    failures.push(`artifact mixes ABI-56 fork table imports with ${FORK_TABLES_MODULE}`);
  }

  for (const entry of imports) {
    if (entry.module === FORK_TABLES_MODULE && supported.has(FORK_TABLES_MODULE)) {
      const identity = `${entry.module}.${entry.name}`;
      const expected = FORK_TABLES_SIGNATURES.get(entry.name);
      if (expected === undefined || entry.kind !== "function") {
        failures.push(`unsupported import in program extension ${identity} (${entry.kind})`);
        continue;
      }
      const matches = functions.filter(candidate => candidate.module === entry.module && candidate.name === entry.name);
      if (matches.length !== 1 || !matchesForkTablesSignature(matches[0]!.signature, expected)) {
        failures.push(`${identity} has an incompatible function signature`);
      }
      continue;
    }
    if (entry.module === MEMORY_GROUP_MODULE && supported.has(MEMORY_GROUP_MODULE)) {
      if (entry.name !== MEMORY_GROUP_IMPORT || entry.kind !== "memory"
          || memoryPointerWidths.length !== 1 || memoryPointerWidths[0] !== 4) {
        failures.push(`incompatible grouped memory import ${entry.module}.${entry.name}`);
      }
      continue;
    }
    if (entry.module === MEMORY_GROUP_GROWTH_MODULE && supported.has(MEMORY_GROUP_GROWTH_MODULE)) {
      const matches = functions.filter(candidate => candidate.module === entry.module && candidate.name === entry.name);
      if (entry.name !== MEMORY_GROUP_GROWTH_IMPORT || entry.kind !== 'function'
          || memoryPointerWidths.length !== 1 || memoryPointerWidths[0] !== 4 || matches.length !== 1
          || matches.some(({ signature }) => signature.params.length !== 1 || signature.params[0] !== 0x7f
            || signature.results.length !== 1 || signature.results[0] !== 0x7f)) {
        failures.push(`incompatible grouped growth import ${entry.module}.${entry.name}`);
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
