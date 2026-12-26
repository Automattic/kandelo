/** Import namespaces are required interfaces, not optional metadata to ignore. */
import { wasmModuleExports, wasmModuleImports } from "./wasm-module-reflection";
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
  LOADER3_IMPORT,
  LOADER3_MODULE,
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
  FORK_TABLES_RESUME_PEEK,
  FORK_RESUME_CONTINUATION_SITES,
  FORK_RESUME_FUNCTIONS,
  FORK_RESUME_POINTER,
  FORK_RESUME_MODULE,
  CONTINUATION_RESUME2_FUNCTIONS,
  CONTINUATION_RESUME2_MODULE,
  CONTINUATION_RESUME3_FUNCTIONS,
  CONTINUATION_RESUME3_MODULE,
  CONTINUATION_LIBRARY_FUNCTIONS,
  CONTINUATION_LIBRARY_GLOBALS,
  CONTINUATION_LIBRARY_KIND,
  CONTINUATION_LIBRARY_MODULE,
  RESUME_MAP_DECLARATION,
  RESUME_MAP_FUNCTIONS,
  RESUME_MAP_MODULE,
  FORK_RESUME_CONTINUATION_SITES_TABLE,
  CONTINUATION_RESUME_FUNCTIONS,
  CONTINUATION_RESUME_MODULE,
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
  [LOADER3_MODULE, LOADER3_IMPORT],
  [STAT_CACHE_MODULE, STAT_CACHE_IMPORT],
  [PSYNC_MODULE, PSYNC_IMPORT],
  [STACK_FAULT_MODULE, STACK_FAULT_IMPORT],
  [CLOCK_MODULE, CLOCK_IMPORT],
  [MEMGROUP_MODULE, MEMGROUP_IMPORT],
  [SYSCALL_SUBMIT_MODULE, SYSCALL_SUBMIT_IMPORT],
  [SYSCALL_SUBMIT2_MODULE, SYSCALL_SUBMIT2_IMPORT],
]);
type TypedExtensionFunction = {
  readonly name: string; readonly params: readonly number[]; readonly results: readonly number[];
};
const FORK_TABLES_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(FORK_TABLES_FUNCTIONS.map((entry) => [entry.name, entry]));
const FORK_RESUME_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(FORK_RESUME_FUNCTIONS.map((entry) => [entry.name, entry]));
const CONTINUATION_RESUME_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(CONTINUATION_RESUME_FUNCTIONS.map((entry) => [entry.name, entry]));
const CONTINUATION_RESUME2_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(CONTINUATION_RESUME2_FUNCTIONS.map((entry) => [entry.name, entry]));
const CONTINUATION_RESUME3_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(CONTINUATION_RESUME3_FUNCTIONS.map((entry) => [entry.name, entry]));
const CONTINUATION_LIBRARY_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(CONTINUATION_LIBRARY_FUNCTIONS.map((entry) => [entry.name, entry]));
/** `kandelo.continuation-library.v1`'s imports that are not functions, by kind. */
const CONTINUATION_LIBRARY_ENTITIES: ReadonlyMap<string, WebAssembly.ImportExportKind> = new Map([
  ...CONTINUATION_LIBRARY_GLOBALS.map(({ name }) => [name, "global"] as const),
  [FORK_RESUME_CONTINUATION_SITES_TABLE, "table"],
]);
const RESUME_MAP_SIGNATURES: ReadonlyMap<string, TypedExtensionFunction> =
  new Map(RESUME_MAP_FUNCTIONS.map((entry) => [entry.name, entry]));
/** Extension modules whose functions each have their own fixed signature. */
const TYPED_EXTENSIONS: ReadonlyMap<string, ReadonlyMap<string, TypedExtensionFunction>> = new Map([
  [FORK_TABLES_MODULE, FORK_TABLES_SIGNATURES],
  [FORK_RESUME_MODULE, FORK_RESUME_SIGNATURES],
  [CONTINUATION_RESUME_MODULE, CONTINUATION_RESUME_SIGNATURES],
  [CONTINUATION_RESUME2_MODULE, CONTINUATION_RESUME2_SIGNATURES],
  [CONTINUATION_RESUME3_MODULE, CONTINUATION_RESUME3_SIGNATURES],
  [CONTINUATION_LIBRARY_MODULE, CONTINUATION_LIBRARY_SIGNATURES],
  [RESUME_MAP_MODULE, RESUME_MAP_SIGNATURES],
]);
/**
 * The replay imports a `kandelo.fork-resume.v1` program does not import: its
 * frames are resumed by generated code, never read back by the program.
 */
const REPLAY_FRAME_IMPORTS: readonly (readonly [string, string])[] = [
  ["env", "__wpk_fork_frame_reserve"],
  ["env", "__wpk_fork_frame_commit"],
  ["env", "__wpk_fork_frame_next"],
  ["env", "__wpk_fork_frame_peek"],
  [FORK_TABLES_MODULE, FORK_TABLES_RESUME_PEEK],
];
/** The ABI-56 `env` imports that `kandelo.fork-tables.v1` replaces. */
const ABI56_FORK_TABLE_IMPORTS: ReadonlySet<string> = new Set([
  "__wpk_fork_resume_table", "__wpk_fork_resume_peek", "__wpk_fork_ref_gc_transit",
]);
const EXTENSION_IMPORT_NAMES: ReadonlySet<string> = new Set([
  ...EXTENSION_IMPORTS.values(), MEMORY_GROUP_GROWTH_IMPORT, ...FORK_TABLES_SIGNATURES.keys(),
  ...FORK_RESUME_SIGNATURES.keys(), ...CONTINUATION_RESUME_SIGNATURES.keys(),
  ...CONTINUATION_RESUME2_SIGNATURES.keys(), ...CONTINUATION_RESUME3_SIGNATURES.keys(),
  ...CONTINUATION_LIBRARY_SIGNATURES.keys(), ...CONTINUATION_LIBRARY_GLOBALS.map(({ name }) => name),
  ...RESUME_MAP_SIGNATURES.keys(),
]);
const implemented = new Set<string>([...EXTENSION_IMPORTS.keys(), ...TYPED_EXTENSIONS.keys()]);

/**
 * `kandelo.resume-map.v1`, which a program or side module imports to say which
 * layout its resume map has. The kernel's generator reads the map, so the host
 * has nothing to do for it.
 */
export const RESUME_MAP_IMPORTS: WebAssembly.Imports = {
  [RESUME_MAP_MODULE]: { [RESUME_MAP_DECLARATION]: () => {} },
};

/** Nullable abstract `any`, in either binary spelling. */
function isAnyref(type: ValueType | undefined, code: number | undefined): boolean {
  if (type === undefined) return code === 0x6e;
  return !type.shared && (type.code === 0x6e || (type.code === 0x63 && type.heapType === -0x12));
}

/**
 * Whether `actual` is `expected`'s signature. `FORK_RESUME_POINTER` stands
 * for the process memory's pointer type, which `pointer` gives (undefined
 * when the process has no single 32- or 64-bit memory).
 */
function matchesTypedSignature(
  actual: FunctionImport["signature"],
  expected: TypedExtensionFunction,
  pointer: number | undefined,
): boolean {
  const same = (
    codes: readonly number[],
    types: readonly ValueType[] | undefined,
    wanted: readonly number[],
  ) => codes.length === wanted.length && wanted.every((code, index) =>
    code === 0x6e
      ? isAnyref(types?.[index], codes[index])
      : codes[index] === (code === FORK_RESUME_POINTER ? pointer : code));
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

/** A version of the process-owned loader interface (`kandelo.loader.v<N>`). */
export type LoaderVersion = 1 | 2 | 3;

/**
 * The process-owned loader version a program imports, or undefined when it
 * imports none. Admission refuses a program that imports two.
 */
export function programLoaderVersion(module: WebAssembly.Module): LoaderVersion | undefined {
  for (const entry of wasmModuleImports(module)) {
    if (entry.kind !== "function") continue;
    if (entry.module === LOADER3_MODULE && entry.name === LOADER3_IMPORT) return 3;
    if (entry.module === LOADER2_MODULE && entry.name === LOADER2_IMPORT) return 2;
    if (entry.module === LOADER_MODULE && entry.name === LOADER_IMPORT) return 1;
  }
  return undefined;
}

/** The versions that resume one saved function at a time. */
const CONTINUATION_RESUME_BY_FUNCTION = [
  CONTINUATION_RESUME2_MODULE, CONTINUATION_RESUME3_MODULE,
] as const;

/**
 * Whether the host generates the code that resumes the module's guest-local
 * continuations, and the module has no part in a fork
 * (`kandelo.continuation-resume.v1`, or a later version without
 * `kandelo.fork-resume.v1`).
 */
export function resumesContinuationsAlone(module: WebAssembly.Module): boolean {
  const modules = new Set(wasmModuleImports(module).map((entry) => entry.module));
  return modules.has(CONTINUATION_RESUME_MODULE)
    || (CONTINUATION_RESUME_BY_FUNCTION.some((version) => modules.has(version))
      && !modules.has(FORK_RESUME_MODULE));
}

/**
 * Whether a program that loads side modules suspends guest-local continuations
 * (the SDK's fibers), with or without a fork path.
 *
 * A program built with `--resume replay` says so only by the capture kind it
 * exports, and one built before `kandelo.continuation-library.v1` not at all.
 */
export function suspendsContinuations(module: WebAssembly.Module): boolean {
  return wasmModuleImports(module).some((entry) =>
    entry.module === CONTINUATION_RESUME_MODULE
    || CONTINUATION_RESUME_BY_FUNCTION.some((version) => entry.module === version)
    || (entry.module === FORK_RESUME_MODULE && entry.name === FORK_RESUME_CONTINUATION_SITES))
    || wasmModuleExports(module).some((entry) => entry.name === CONTINUATION_LIBRARY_KIND);
}

export function describeProgramExtensionFailures(
  imports: readonly Import[],
  functions: readonly FunctionImport[],
  memoryPointerWidths: readonly number[],
  supported: ReadonlySet<string> = implemented,
): string[] {
  const failures: string[] = [];
  const importsModule = (module: string) => functions.some(entry => entry.module === module);
  const loaders = [LOADER_MODULE, LOADER2_MODULE, LOADER3_MODULE].filter(importsModule);
  if (loaders.length > 0 &&
      functions.some(({ module, name }) =>
        module === "env" && (ABI56_LOADER_IMPORTS as readonly string[]).includes(name))) {
    failures.push("artifact mixes the ABI-56 loader with the process-owned loader");
  }
  // Mirrors crates/wasm-artifact: one loader version decides how every
  // mapped side module binds (by export name in v1, by table slot since v2).
  if (loaders.length > 1) failures.push(`artifact mixes ${loaders.join(" with ")}`);

  if (supported.has(FORK_TABLES_MODULE)
      && imports.some((entry) => entry.module === FORK_TABLES_MODULE)
      && imports.some((entry) => entry.module === "env" && ABI56_FORK_TABLE_IMPORTS.has(entry.name))) {
    failures.push(`artifact mixes ABI-56 fork table imports with ${FORK_TABLES_MODULE}`);
  }

  if (supported.has(FORK_RESUME_MODULE) && imports.some((entry) => entry.module === FORK_RESUME_MODULE)) {
    const replay = REPLAY_FRAME_IMPORTS.find(([module, name]) =>
      imports.some((entry) => entry.module === module && entry.name === name));
    if (replay) {
      failures.push(`artifact mixes the replay import ${replay[0]}.${replay[1]} with ${FORK_RESUME_MODULE}`);
    }
    if (imports.some((entry) => entry.module === CONTINUATION_RESUME_MODULE)) {
      failures.push(`artifact mixes ${CONTINUATION_RESUME_MODULE} with ${FORK_RESUME_MODULE}`);
    }
  }
  // One resume map describes one way of resuming, so a program declares one.
  const byFunction = CONTINUATION_RESUME_BY_FUNCTION.filter((module) =>
    supported.has(module) && imports.some((entry) => entry.module === module));
  if (byFunction.length > 1) failures.push(`artifact mixes ${byFunction[0]} with ${byFunction[1]}`);
  for (const module of byFunction) {
    if (imports.some((entry) => entry.module === CONTINUATION_RESUME_MODULE)) {
      failures.push(`artifact mixes ${CONTINUATION_RESUME_MODULE} with ${module}`);
    }
    if (imports.some((entry) =>
      entry.module === FORK_RESUME_MODULE && entry.name === FORK_RESUME_CONTINUATION_SITES)) {
      failures.push(`artifact mixes ${module} with ${FORK_RESUME_CONTINUATION_SITES}`);
    }
  }
  for (const module of [
    FORK_RESUME_MODULE, CONTINUATION_RESUME_MODULE, ...CONTINUATION_RESUME_BY_FUNCTION,
  ]) {
    if (supported.has(module) && imports.some((entry) => entry.module === module)
        && (memoryPointerWidths.length !== 1 || (memoryPointerWidths[0] !== 4 && memoryPointerWidths[0] !== 8))) {
      failures.push(`${module} requires one 32- or 64-bit process memory`);
    }
  }
  const pointer = memoryPointerWidths.length === 1
    ? ({ 4: 0x7f, 8: 0x7e } as Record<number, number>)[memoryPointerWidths[0]!]
    : undefined;

  for (const entry of imports) {
    const typed = TYPED_EXTENSIONS.get(entry.module);
    if (typed !== undefined && supported.has(entry.module)) {
      const identity = `${entry.module}.${entry.name}`;
      // The engine checks the types of these when it links the module.
      if (entry.module === CONTINUATION_LIBRARY_MODULE && entry.kind !== "function"
          && CONTINUATION_LIBRARY_ENTITIES.get(entry.name) === entry.kind) continue;
      const expected = typed.get(entry.name);
      if (expected === undefined || entry.kind !== "function") {
        failures.push(`unsupported import in program extension ${identity} (${entry.kind})`);
        continue;
      }
      const matches = functions.filter(candidate => candidate.module === entry.module && candidate.name === entry.name);
      if (matches.length !== 1 || !matchesTypedSignature(matches[0]!.signature, expected, pointer)) {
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
