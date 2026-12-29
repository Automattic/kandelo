/**
 * The instances of a process's shared libraries in one Worker (`dylink.ts`):
 * how a new one gets its place, how another thread or a fork child takes it
 * over, and what is left when one fails. libc's half, which chooses what an
 * import is bound to, runs in the programs of `dlopen-e2e.test.ts` and others;
 * here `support/loader-process.ts` stands in for it.
 */
import { describe, it, expect, vi } from "vitest";
import {
  createCppExceptionTag,
  createLongjmpTag,
  WorkerLibraries,
  type CatchUpOptions,
  type DylinkForkActivationOwner,
  type DylinkForkActivationRequest,
  type LibraryOptions,
  type LoadedLibrary,
} from "../src/program/dylink.ts";
import { loaderProcess } from "./support/loader-process";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { tmpdir } from "node:os";
import v8 from "node:v8";
import { runInNewContext } from "node:vm";
import { fileURLToPath } from "node:url";
import { LINKED_FRAME_FORMAT_SECTION } from "../src/program/fork-continuation";
import {
  ABI_VERSION,
  WPK_FORK_CAP_ACTIVATION_STATE_SAFE as FORK_CAP_ACTIVATION_STATE_SAFE,
  WPK_FORK_CAP_SIDE_ENTRY as FORK_CAP_SIDE_ENTRY,
  WPK_FORK_CAPABILITIES_SECTION as FORK_CAPABILITIES_SECTION,
  WPK_FORK_CAPABILITIES_VERSION as FORK_CAPABILITIES_VERSION,
  WPK_FORK_REQUIRED_EXPORTS,
} from "../src/generated/abi";
import { ForkAnyrefTransitTable } from "../src/program/fork-anyref-transit";
import { DECLARATION_IMPORTS } from "../src/program/program-extensions";
import { continuationLibraryImports } from "../src/program/continuation-library";
import {
  CONTINUATION_LIBRARY_MODULE,
  FORK_RESUME_FRAME_COMMIT,
  FORK_RESUME_FRAME_RESERVE,
  FORK_RESUME_IN_PLACE,
  FORK_RESUME_MODULE,
  FORK_TABLES_MODULE,
  FORK_TABLES_RESUME_PEEK,
  LOADER_FORK_STAND_IN,
} from "../src/generated/program-extensions";
import {
  createForkUnwindTag,
  FORK_UNWIND_TAG_IMPORT_NAME,
} from "../src/program/fork-unwind-transport";

import { LIBRARY_ROLES } from "../src/program/program-facts";
import { readLibrary } from "./support/wasm-reader";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const forkInstrument = join(repoRoot, "scripts", "run-wasm-fork-instrument.sh");

function hasCompiler(compiler = "wasm32posix-cc"): boolean {
  try {
    execFileSync(compiler, ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

/**
 * Build a shared Wasm library from C source, with a Wasm export for each symbol.
 *
 * WHY it runs the linker itself: the SDK's libraries name their symbols only in
 * the index that libc reads. Without libc, these tests look them up among the
 * exports.
 */
function buildSharedLib(
  source: string,
  name: string,
  compiler = "wasm32posix-cc",
): Uint8Array {
  const dir = join(tmpdir(), "wasm-dylink-test");
  mkdirSync(dir, { recursive: true });
  const srcPath = join(dir, `${name}.c`);
  const objectPath = join(dir, `${name}.o`);
  const soPath = join(dir, `${name}.so`);
  writeFileSync(srcPath, source);
  execFileSync(compiler, ["-c", "-fPIC", "-O2", srcPath, "-o", objectPath], { stdio: "pipe" });
  execFileSync(join(process.env.LLVM_BIN ?? "", "wasm-ld"), [
    "-m", compiler.startsWith("wasm64") ? "wasm64" : "wasm32",
    "--experimental-pic", "--shared", "--shared-memory", "--extra-features=atomics,bulk-memory",
    "--unresolved-symbols=import-dynamic", "--export-dynamic",
    ...["__wasm_init_tls", "__tls_base", "__tls_size", "__tls_align"].map((name) => `--export-if-defined=${name}`),
    objectPath, "-o", soPath,
  ], { stdio: "pipe" });
  return new Uint8Array(readFileSync(soPath));
}

/** Compile a tiny side module and prepend the required first dylink.0 section. */
function appendCustomSection(module: Uint8Array, name: string, data: Uint8Array): Uint8Array {
  const nameBytes = new TextEncoder().encode(name);
  const payloadSize = 1 + nameBytes.length + data.length;
  if (nameBytes.length >= 128 || payloadSize >= 128) {
    throw new Error("test custom section helper only supports one-byte LEB lengths");
  }
  const section = new Uint8Array(2 + payloadSize);
  section[0] = 0;
  section[1] = payloadSize;
  section[2] = nameBytes.length;
  section.set(nameBytes, 3);
  section.set(data, 3 + nameBytes.length);
  const out = new Uint8Array(module.length + section.length);
  out.set(module);
  out.set(section, module.length);
  return out;
}

function buildDylinkWat(
  wat: string,
  name: string,
  forkCapabilities?: number,
  tableSize = 0,
  memorySize = 0,
  wat2wasmFlags: string[] = [],
  tlsExports: string[] = [],
  abiVersion: number | null = ABI_VERSION,
  neededDynlibs: string[] = [],
): Uint8Array {
  const dir = join(tmpdir(), "wasm-dylink-wat-test");
  mkdirSync(dir, { recursive: true });
  const watPath = join(dir, `${name}.wat`);
  const wasmPath = join(dir, `${name}.wasm`);
  let linkedWat = forkCapabilities !== undefined
      && (forkCapabilities & FORK_CAP_SIDE_ENTRY) !== 0
    ? wat.replace("(module", `(module
          (import "env" "__wpk_fork_frame_reserve" (func (param i32) (result i32)))
          (import "env" "__wpk_fork_frame_commit" (func (param i32)))
          (import "env" "__wpk_fork_frame_next" (func (param i32) (result i32)))`)
    : wat;
  if (forkCapabilities !== undefined && abiVersion !== null) {
    const moduleEnd = linkedWat.lastIndexOf(")");
    if (moduleEnd < 0) throw new Error("test WAT has no module terminator");
    linkedWat = `${linkedWat.slice(0, moduleEnd)}
          (func (export "__abi_version") (result i32) i32.const ${abiVersion})
        ${linkedWat.slice(moduleEnd)}`;
  }
  writeFileSync(watPath, linkedWat);
  execFileSync("wat2wasm", ["--enable-threads", ...wat2wasmFlags, watPath, "-o", wasmPath], {
    stdio: "pipe",
  });
  const module = new Uint8Array(readFileSync(wasmPath));
  const dylinkName = new TextEncoder().encode("dylink.0");
  // Memory-info subsection: size, align=0, table size, table align=0.
  // Optional export-info entries pin TLS-relative relocation behavior.
  const exportInfoBody = tlsExports.flatMap((exportName) => {
    const bytes = [...new TextEncoder().encode(exportName)];
    if (bytes.length >= 128) throw new Error("test TLS export name is too long");
    return [bytes.length, ...bytes, 0x80, 0x02]; // WASM_SYMBOL_TLS (0x100), LEB128
  });
  const exportInfo = tlsExports.length > 0
    ? [3, 1 + exportInfoBody.length, tlsExports.length, ...exportInfoBody]
    : [];
  const neededBody = neededDynlibs.flatMap((libraryName) => {
    const bytes = [...new TextEncoder().encode(libraryName)];
    if (bytes.length >= 128) throw new Error("test dependency name is too long");
    return [bytes.length, ...bytes];
  });
  const neededInfo = neededDynlibs.length > 0
    ? [2, 1 + neededBody.length, neededDynlibs.length, ...neededBody]
    : [];
  const payload = new Uint8Array(
    1 + dylinkName.length + 6 + neededInfo.length + exportInfo.length,
  );
  if (payload.length >= 128) {
    throw new Error("test dylink section helper only supports one-byte LEB lengths");
  }
  payload[0] = dylinkName.length;
  payload.set(dylinkName, 1);
  payload.set([1, 4, memorySize, 0, tableSize, 0], 1 + dylinkName.length);
  payload.set(neededInfo, 1 + dylinkName.length + 6);
  payload.set(exportInfo, 1 + dylinkName.length + 6 + neededInfo.length);
  const section = new Uint8Array(2 + payload.length);
  section[0] = 0;
  section[1] = payload.length;
  section.set(payload, 2);
  const out = new Uint8Array(module.length + section.length);
  out.set(module.subarray(0, 8), 0);
  out.set(section, 8);
  out.set(module.subarray(8), 8 + section.length);
  if (forkCapabilities === undefined) return out;
  let marked = appendCustomSection(
        out,
        FORK_CAPABILITIES_SECTION,
        new Uint8Array([
          FORK_CAPABILITIES_VERSION,
          forkCapabilities | FORK_CAP_ACTIVATION_STATE_SAFE,
        ]),
      );
  if ((forkCapabilities & FORK_CAP_SIDE_ENTRY) !== 0) {
    marked = appendCustomSection(
      marked,
      LINKED_FRAME_FORMAT_SECTION,
      new Uint8Array([
        0x4b, 0x4c, 0x43, 0x46,
        1, 0, 24, 0, 4, 8, 3, 0,
        32, 0, 0, 0,
        24, 0, 0, 0,
        8, 0, 0, 0,
      ]),
    );
  }
  return marked;
}

/** Build a real ABI-43 side artifact instead of hand-maintaining its contract. */
function buildInstrumentedDylinkWat(
  wat: string,
  name: string,
  neededDynlibs: string[] = [],
  memorySize = 0,
): Uint8Array {
  const dir = join(tmpdir(), "wasm-dylink-instrumented-test");
  mkdirSync(dir, { recursive: true });
  const inputPath = join(dir, `${name}.input.wasm`);
  const outputPath = join(dir, `${name}.instrumented.wasm`);
  const moduleEnd = wat.lastIndexOf(")");
  if (moduleEnd < 0) throw new Error("instrumented test WAT has no module terminator");
  const versionedWat = `${wat.slice(0, moduleEnd)}
    (func (export "__abi_version") (result i32) i32.const ${ABI_VERSION})
  ${wat.slice(moduleEnd)}`;
  writeFileSync(
    inputPath,
    buildDylinkWat(
      versionedWat,
      `${name}-raw`,
      undefined,
      0,
      memorySize,
      [],
      [],
      null,
      neededDynlibs,
    ),
  );
  execFileSync(
    "bash",
    [forkInstrument, inputPath, "-o", outputPath, "--entry", "env.fork"],
    { cwd: repoRoot, stdio: "pipe" },
  );
  return new Uint8Array(readFileSync(outputPath));
}

interface TestForkActivationOwner {
  readonly owner: DylinkForkActivationOwner;
  readonly prepares: DylinkForkActivationRequest[];
  readonly registered: Array<{ activationId: number; instance: WebAssembly.Instance }>;
  readonly unregistered: number[];
  readonly active: ReadonlySet<number>;
  readonly forkImport: () => number;
  readonly wrappedImports: WebAssembly.Imports[];
}

/**
 * Minimal process owner for loader contract tests.
 *
 * The real worker binds state arenas and typed codecs. These fixtures never
 * execute a continuation, so inert functions are sufficient; tables and the
 * private exception tag still use their exact WebAssembly types. The owner
 * serves the `kandelo.fork-tables.v1` namespace and the frame storage each on-demand activation imports from
 * `kandelo.fork-resume.v1`.
 */
function createTestForkActivationOwner(): TestForkActivationOwner {
  const prepares: DylinkForkActivationRequest[] = [];
  const registered: Array<{
    activationId: number;
    instance: WebAssembly.Instance;
  }> = [];
  const unregistered: number[] = [];
  const wrappedImports: WebAssembly.Imports[] = [];
  const active = new Set<number>();
  const gcTransit = new ForkAnyrefTransitTable();
  const resumeTable = new WebAssembly.Table({ initial: 1, element: "anyfunc" });
  const unwindTag = createForkUnwindTag();
  const forkImport = () => -12;
  const emptyProgram = new WebAssembly.Instance(
    new WebAssembly.Module(Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0)),
  );

  const owner: DylinkForkActivationOwner = {
    role: LIBRARY_ROLES.forking,
    programExtensionImports: {
      [FORK_TABLES_MODULE]: {
        [FORK_TABLES_RESUME_PEEK]: () => {
          throw new Error("test fork owner never replays a continuation");
        },
        ...gcTransit.accessors,
      },
      ...DECLARATION_IMPORTS,
    },
    activationExtensions: [FORK_RESUME_MODULE, CONTINUATION_LIBRARY_MODULE],
    prepare(request) {
      const { activationId } = request;
      prepares.push(request);
      if (active.has(activationId)) {
        throw new Error(`duplicate test activation id ${activationId}`);
      }
      active.add(activationId);

      const env: Record<string, WebAssembly.ImportValue> = {};
      for (const imported of WebAssembly.Module.imports(request.module)) {
        if (imported.module !== "env") continue;
        if (imported.name === "fork") {
          env[imported.name] = forkImport;
        } else if (imported.name === "__wpk_fork_ref_gc_transit") {
          env[imported.name] = gcTransit.table;
        } else if (imported.name === "__wpk_fork_resume_table") {
          env[imported.name] = resumeTable;
        } else if (
          imported.name === FORK_UNWIND_TAG_IMPORT_NAME
          && (imported.kind as string) === "tag"
        ) {
          env[imported.name] =
            unwindTag as unknown as WebAssembly.ImportValue;
        } else if (
          imported.name.startsWith("__wpk_fork_")
          && imported.kind === "function"
        ) {
          env[imported.name] = () => 0;
        } else if (
          imported.name.startsWith("__wpk_fork_")
          && imported.kind === "global"
        ) {
          env[imported.name] =
            imported.name === "__wpk_fork_module_state_table_generation_addr"
              ? new WebAssembly.Global(
                  { value: "i64", mutable: false },
                  0n,
                )
              : new WebAssembly.Global(
                  { value: "i32", mutable: false },
                  activationId,
                );
        }
      }

      let released = false;
      return {
        activationId,
        env,
        extensionImports: {
          [FORK_RESUME_MODULE]: {
            [FORK_RESUME_FRAME_RESERVE]: () => 0,
            [FORK_RESUME_FRAME_COMMIT]: () => {},
            [FORK_RESUME_IN_PLACE]: () => {
              throw new Error("test fork owner never resumes a frame");
            },
          },
          // As for a program without continuations.
          ...continuationLibraryImports(emptyProgram, activationId),
        },
        restoresTable: false,
        wrapImports(imports) {
          wrappedImports.push(imports);
          return imports;
        },
        register(instance) {
          registered.push({ activationId, instance });
        },
        unregister() {
          if (released) throw new Error(`test activation ${activationId} released twice`);
          released = true;
          active.delete(activationId);
          unregistered.push(activationId);
        },
      };
    },
  };

  return {
    owner,
    prepares,
    registered,
    unregistered,
    active,
    forkImport,
    wrappedImports,
  };
}

/** Options of a program that can fork, as `buildDlopenImports` makes them. */
const withOwner = (owner: DylinkForkActivationOwner): Partial<LibraryOptions> => ({
  forkActivationOwner: owner, programExtensionImports: owner.programExtensionImports,
});

const call = (library: LoadedLibrary, name: string, ...args: (number | bigint)[]): unknown =>
  (library.instance.exports[name] as (...args: (number | bigint)[]) => unknown)(...args);

const COPIED: CatchUpOptions = { memoryOwnership: "copied", threadLocalStorage: "inherit" };
const BORROWED: CatchUpOptions = { memoryOwnership: "borrowed", threadLocalStorage: "inherit" };
const THREAD: CatchUpOptions = { threadLocalStorage: "fresh" };

describe.skipIf(!hasCompiler())("the reader's facts of a library", () => {
  it("parses a simple shared library", () => {
    const wasmBytes = buildSharedLib(
      `int add(int a, int b) { return a + b; }`,
      "simple",
    );
    const { metadata } = readLibrary(wasmBytes);
    expect(metadata.memorySize).toBe(0); // No static data
    expect(metadata.tableSize).toBe(0);  // No function pointers
    expect(metadata.neededDynlibs).toEqual([]);
  });

  it("parses a library with static data", () => {
    const wasmBytes = buildSharedLib(
      `
      static int counter = 42;
      int get_counter(void) { return counter; }
      void inc_counter(void) { counter++; }
      `,
      "with-data",
    );
    const { metadata } = readLibrary(wasmBytes);
    expect(metadata.memorySize).toBeGreaterThan(0); // Has static data
  });

  it("tells a weak import from a required one", () => {
    // The loader leaves a weak import unbound when nothing defines it.
    const wasmBytes = buildSharedLib(
      `
      __attribute__((weak)) int optional(void);
      int required(void);
      int call(void) { return optional ? optional() : required(); }
      `,
      "weak-import",
    );
    expect(readLibrary(wasmBytes).metadata.weakImports).toEqual(new Set(["optional"]));
  });

  it("refuses Wasm that is no shared library", () => {
    // A minimal valid Wasm module (magic + version + empty)
    const normalWasm = new Uint8Array([
      0x00, 0x61, 0x73, 0x6d, // magic
      0x01, 0x00, 0x00, 0x00, // version
      0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type section
    ]);
    expect(() => readLibrary(normalWasm)).toThrow();
  });

  it("refuses data that is no Wasm", () => {
    expect(() => readLibrary(new Uint8Array([1, 2, 3]))).toThrow();
  });
});

describe("a new library", () => {
  it("gets cleared memory and slots of its own, and is relocated once", () => {
    // Its start fills memory, and its relocations add an address.
    const bytes = buildDylinkWat(`(module
      (import "env" "memory" (memory 1 100 shared))
      (import "env" "__memory_base" (global $memory i32))
      (import "env" "__table_base" (global $table i32))
      (import "env" "__indirect_function_table" (table 1 funcref))
      (func $start (export "__wasm_init_memory")
        global.get $memory global.get $memory i32.load i32.const 7 i32.add i32.store)
      (start $start)
      (func (export "__wasm_apply_data_relocs")
        global.get $memory global.get $memory i32.load i32.const 100 i32.add i32.store)
      (func (export "read") (result i32) global.get $memory i32.load)
      (func $two (result i32) i32.const 2)
      (elem (global.get $table) $two $two))`, "placed", undefined, 2, 16);
    const process = loaderProcess();
    new Uint8Array(process.memory.buffer, 1024).fill(0xee);
    const { libraries, options, load } = process.thread();
    const [one, other] = [load("one.so", bytes), load("other.so", bytes)];
    expect([call(one, "read"), call(other, "read")]).toEqual([107, 107]);
    expect([one.tableBase, other.tableBase, libraries.reserveTable()]).toEqual([1, 3, 5]);
    expect(other.memoryBase).toBeGreaterThanOrEqual(one.memoryBase + 16);
    expect((options.table.get(4) as () => number)()).toBe(2);
    expect(() => load("one.so", bytes)).toThrow("it is loaded already");
  });

  it("reads the addresses that libc chose, and its own", () => {
    const bytes = buildDylinkWat(`(module
      (import "env" "memory" (memory 1 100 shared))
      (import "GOT.mem" "data" (global $data (mut i32)))
      (import "GOT.mem" "data" (global $again (mut i32)))
      (import "GOT.mem" "own" (global $own (mut i32)))
      (import "GOT.func" "f" (global $f (mut i32)))
      (import "GOT.mem" "__dso_handle" (global $dso (mut i32)))
      (func (export "addresses") (result i32 i32 i32 i32 i32)
        i32.const 5000 global.set $data
        global.get $data global.get $again global.get $own global.get $f global.get $dso))`,
    "addresses", undefined, 1, 32);
    const { load } = loaderProcess().thread({
      bindings: () => ({
        functions: new Map(), localFunctions: new Map(), providers: new Set(),
        globals: new Map([
          ["mem:data", { address: 4096, relative: false }], ["mem:own", { address: 8, relative: true }],
          ["func:f", { address: 0, relative: true }],
        ]),
      }),
    });
    const library = load("addresses.so", bytes);
    // Two imports of one symbol share its cell.
    expect(call(library, "addresses")).toEqual([5000, 5000, library.memoryBase + 8, library.tableBase, library.memoryBase]);
    const { load: unbound } = loaderProcess().thread();
    expect(() => unbound("addresses.so", bytes)).toThrow("missing planned GOT.mem binding for data");
  });

  it("leaves nothing but a gap in the table when it fails", () => {
    const trap = (name: string, relocations: string) => buildDylinkWat(`(module
      (import "env" "memory" (memory 1 100 shared))
      (import "env" "__table_base" (global $table i32))
      (import "env" "__indirect_function_table" (table 1 funcref))
      (func $f) (elem (global.get $table) $f $f)
      (func (export "__wasm_apply_data_relocs") ${relocations}))`, name, undefined, 2, 16);
    const process = loaderProcess();
    const mutations: [number, number][] = [];
    const { libraries, options, load } = process.thread({ onTableMutation: (_, first, count) => mutations.push([first, count]) });
    expect(() => load("failed.so", trap("trapping", "unreachable"))).toThrow(WebAssembly.RuntimeError);
    expect(process.mapped.size).toBe(0);
    expect(libraries.get("failed.so")).toBeUndefined();
    expect([1, 2].map((slot) => options.table.get(slot))).toEqual([null, null]);
    expect(mutations.at(-1)).toEqual([1, 2]);
    // The next one goes behind the gap, in every thread.
    const library = load("fine.so", trap("not-trapping", ""));
    expect([library.tableBase, libraries.reserveTable()]).toEqual([3, 5]);
    const other = process.thread();
    other.libraries.catchUp(process.list(library), THREAD);
    expect(other.libraries.get("fine.so")).toMatchObject({ tableBase: 3, memoryBase: library.memoryBase });
    expect(other.libraries.reserveTable()).toBe(5);
  });

  it("has the program's stack guard and tags", () => {
    const bytes = buildDylinkWat(`(module
      (import "env" "__stack_limit" (global $limit (mut i32)))
      (import "env" "__stack_base" (global $base (mut i32)))
      (import "env" "__stack_check_suspend" (global $suspend (mut i32)))
      (import "env" "__kandelo_stack_overflow" (func $overflow (param i32)))
      (func (export "probe")
        global.get $limit global.get $base i32.add call $overflow
        i32.const 1 global.set $suspend))`, "shared-stack-guard");
    const global = (value: number) => new WebAssembly.Global({ value: "i32", mutable: true }, value);
    const [limit, base, suspend] = [global(32), global(128), global(0)];
    const faults: number[] = [];
    const { load } = loaderProcess().thread({ programExports: {
      __stack_limit: limit, __stack_base: base, __stack_check_suspend: suspend,
      __kandelo_stack_overflow: (pointer: number) => { faults.push(pointer); },
    } });
    const side = load("libshared-stack-guard.so", bytes);
    limit.value = 64;
    call(side, "probe");
    expect([faults, suspend.value]).toEqual([[192], 1]);
  });

  it.runIf(typeof WebAssembly.Tag === "function").each([[4, "i32", 37], [8, "i64", 37n]] as const)(
    "throws the process's longjmp and C++ exceptions (%i-byte pointers)", (ptrWidth, type, value) => {
      const bytes = buildDylinkWat(`(module
        (tag $longjmp (import "env" "__c_longjmp") (param ${type}))
        (tag $cpp (import "env" "__cpp_exception") (param ${type}))
        (func (export "jump") (param ${type}) local.get 0 throw $longjmp)
        (func (export "raise") (param ${type}) local.get 0 throw $cpp))`,
      `tags-${type}`, undefined, 0, 0, ["--enable-exceptions"]);
      const tags = { longjmpTag: createLongjmpTag(ptrWidth), cppExceptionTag: createCppExceptionTag(ptrWidth) };
      const { load } = loaderProcess().thread({ ptrWidth, ...tags });
      const library = load("tags.so", bytes);
      for (const [name, tag] of [["jump", tags.longjmpTag], ["raise", tags.cppExceptionTag]] as const) {
        let caught: { is(tag?: WebAssembly.Tag): boolean; getArg(tag: WebAssembly.Tag | undefined, index: number): unknown } | undefined;
        try { call(library, name, value); } catch (error) { caught = error as never; }
        expect([caught!.is(tag), caught!.getArg(tag, 0)]).toEqual([true, value]);
      }
      const lookalike = loaderProcess().thread({ ptrWidth, ...tags, longjmpTag: {} as WebAssembly.Tag });
      expect(() => lookalike.load("tags.so", bytes)).toThrow("must be an actual WebAssembly.Tag");
    });
});

describe("a function that another library defines", () => {
  /** `libuser.so`, whose `ask` adds what `answer` and a host function
   * return, and the names of the imports that went through JavaScript. */
  const load = (answer: string, importModule: string) => {
    const provider = buildDylinkWat(`(module (func (export "answer") ${answer}))`, "direct-import-provider");
    const user = buildDylinkWat(`(module
      (import "${importModule}" "answer" (func $answer (result i32)))
      (import "env" "host_service" (func $host (result i32)))
      (func (export "ask") (result i32) (i32.add (call $answer) (call $host))))`,
      "direct-import-user",
    );
    const routed: string[] = [];
    const thread = loaderProcess().thread({
      routeFunctionImport: (imported, implementation) => {
        routed.push(imported.name);
        return (...args: unknown[]) => implementation(...args);
      },
    }, { host_service: () => 100 });
    thread.load("libprovider.so", provider);
    const library = thread.load("libuser.so", user);
    expect(library.dependencies).toEqual(new Set(["libprovider.so"]));
    return { result: call(library, "ask"), routed };
  };

  it.each(["env", "napi"])("is called without a JavaScript wrapper (import module %s)", (importModule) => {
    // Only a host function can throw a JavaScript error that needs handling.
    expect(load("(result i32) i32.const 42", importModule)).toEqual({ result: 142, routed: ["host_service"] });
  });

  it("may have another type than the library expects", () => {
    const { result, routed } = load("nop", "env");
    expect(result).toBe(100);
    expect(routed).toContain("answer");
  });
});

it("keeps nothing it only linked a library with", async () => {
  // LLVM's libraries import and export hundreds of thousands of names. Each
  // thread of a program links its own instances and keeps what the loader
  // keeps.
  v8.setFlagsFromString("--expose-gc");
  const collect = runInNewContext("gc") as () => void;
  const bytes = buildDylinkWat(`(module
    (import "env" "weak" (func $weak (result i32)))
    (import "env" "own" (func $own (result i32)))
    (import "env" "__indirect_function_table" (table 1 funcref))
    (import "env" "__table_base" (global $table_base i32))
    (func $defined (export "own") (result i32) i32.const 7)
    (elem (global.get $table_base) func $defined)
    (func (export "ask") (result i32) (call $own))
    (func (export "ask_weak") (result i32) (call $weak)))`, "linked-once", undefined, 1);
  let bindings: WeakRef<object> | undefined;
  const { load } = loaderProcess().thread({
    bindings: () => {
      const made = {
        functions: new Map([["env", new Map<string, Function>([["weak", () => 5]])]]),
        localFunctions: new Map([["env", new Map([["own", { address: 0, exportName: "own" }]])]]),
        globals: new Map(),
        providers: new Set<string>(),
      };
      bindings = new WeakRef(made);
      return made;
    },
  });
  const library = load("libonce.so", bytes);
  // A WeakRef holds its target until the job that made it ends.
  await new Promise((resolve) => setTimeout(resolve));
  collect();
  expect(bindings!.deref()).toBeUndefined();
  expect([call(library, "ask"), call(library, "ask_weak")]).toEqual([7, 5]);
});

describe("a library that the process has", () => {
  const plain = (name: string, value: number, tableSize = 1) => buildDylinkWat(`(module
    (import "env" "memory" (memory 1 100 shared))
    (import "env" "__memory_base" (global $memory i32))
    (import "env" "__table_base" (global $table i32))
    (import "env" "__indirect_function_table" (table 1 funcref))
    (func (export "__wasm_apply_data_relocs") global.get $memory i32.const ${value} i32.store)
    (func (export "read") (result i32) global.get $memory i32.load)
    (func $value (result i32) i32.const ${value})
    (elem (global.get $table) ${"$value ".repeat(tableSize)}))`, name, undefined, tableSize, 16);

  it("is taken over by another thread at the same place, without writing to it", () => {
    const process = loaderProcess(), [one, other] = [process.thread(), process.thread()];
    const [a, b] = [one.load("a.so", plain("known-a", 1)), one.load("b.so", plain("known-b", 2, 3))];
    // The program goes on meanwhile.
    new DataView(process.memory.buffer).setInt32(a.memoryBase, 55, true);
    const mapped = process.mapped.size;
    other.libraries.catchUp(process.list(a, b), THREAD);
    expect(process.mapped.size).toBe(mapped);
    expect(call(other.libraries.get("a.so")!, "read")).toBe(55);
    for (let slot = 1; slot < 5; slot++) {
      const [ours, theirs] = [one, other].map(({ options }) => options.table.get(slot) as () => number);
      expect(theirs).not.toBe(ours);
      expect(theirs!()).toBe(ours!());
    }
    // Nothing is made anew when nothing is.
    const known = other.libraries.get("a.so");
    other.libraries.catchUp({ ...process.list(a, b), libraries: [] }, THREAD);
    other.libraries.catchUp(process.list(a, b), THREAD);
    expect(other.libraries.get("a.so")).toBe(known);
  });

  it("goes from every thread, and another may come with its name", () => {
    const process = loaderProcess(), [one, other] = [process.thread(), process.thread()];
    const [a, b] = [one.load("a.so", plain("goes-a", 1)), one.load("b.so", plain("goes-b", 2, 3))];
    other.libraries.catchUp(process.list(a, b), THREAD);
    const before = other.libraries.get("b.so")!;
    one.libraries.remove(b);
    expect([...process.mapped.keys()]).toEqual([a.mapping!.address]);
    const again = one.load("b.so", plain("goes-again", 3));
    other.libraries.catchUp(process.list(a, again), THREAD);
    const now = other.libraries.get("b.so")!;
    expect(now).not.toBe(before);
    expect([now.number, now.tableBase]).toEqual([again.number, 5]);
    expect([2, 3, 4].map((slot) => other.options.table.get(slot))).toEqual([null, null, null]);
    expect((other.options.table.get(5) as () => number)()).toBe(3);
    other.libraries.catchUp({ numbers: new Set(), libraries: [] }, THREAD);
    expect(other.libraries.get("a.so")).toBeUndefined();
    // Its memory is the process's, and was unmapped by the thread that closed it.
    expect(process.unmapped).toEqual([b.mapping!.address]);
    expect(() => other.libraries.catchUp({ numbers: new Set([99]), libraries: [] }, THREAD)).toThrow("other libraries than its process");
  });

  it("stays where it is when a thread fails to take it over", () => {
    const process = loaderProcess(), one = process.thread();
    const library = one.load("a.so", plain("stays", 1));
    const other = process.thread({ bindings: () => { throw new Error("no binding"); } });
    expect(() => other.libraries.catchUp(process.list(library), THREAD)).toThrow("no binding");
    const late = process.thread({ onImportFailure: undefined });
    late.libraries.reserveTable(9);
    expect(() => late.libraries.catchUp(process.list(library), THREAD)).toThrow("more than the library's place 1");
    expect(process.unmapped).toEqual([]);
  });

  it("is needed while another library binds something of it", () => {
    const { libraries, load } = loaderProcess().thread();
    load("provider.so", buildDylinkWat('(module (func (export "f")))', "needed-provider"));
    const user = load("user.so", buildDylinkWat('(module (import "env" "f" (func)))', "needed-user"));
    expect([libraries.isNeeded("provider.so"), libraries.isNeeded("user.so")]).toEqual([true, false]);
    libraries.remove(user);
    expect(libraries.isNeeded("provider.so")).toBe(false);
  });
});

describe("a library in a vfork child, on its parent's memory", () => {
  const takeOver = (name: string, wat: string) => {
    const bytes = buildDylinkWat(wat, name, undefined, 0, 4);
    const process = loaderProcess(), address = 4096;
    new DataView(process.memory.buffer).setInt32(address, 77, true);
    const library = { name, number: 1, recordGeneration: 1, memoryBase: address, tableBase: 1, moduleBytes: bytes };
    const { libraries } = process.thread();
    const caught = (() => {
      try { libraries.catchUp({ numbers: new Set([1]), libraries: [library] }, BORROWED); return ""; } catch (error) { return String(error); }
    })();
    expect(new DataView(process.memory.buffer).getInt32(address, true)).toBe(77);
    return { library: libraries.get(name), caught };
  };
  const memory = '(import "env" "memory" (memory 1 100 shared)) (import "env" "__memory_base" (global $base i32))';

  it("writes nothing there", () => {
    const { library } = takeOver("borrowed-no-writes", `(module ${memory}
      (func $write (param i32) global.get $base local.get 0 i32.store)
      (func $start (export "__wasm_init_memory") i32.const 91 call $write)
      (start $start)
      (func (export "__wasm_apply_data_relocs") i32.const 92 call $write)
      (func (export "read") (result i32) global.get $base i32.load))`);
    expect(call(library!, "read")).toBe(77);
  });

  it("is refused if it would", () => {
    expect(takeOver("borrowed-active-data", `(module ${memory} (data (i32.const 4096) "\\01\\00\\00\\00"))`).caught)
      .toContain("borrowed replay requires passive data segments");
    expect(takeOver("borrowed-unknown-start", `(module ${memory}
      (func $start global.get $base i32.const 93 i32.store) (start $start))`).caught)
      .toContain("cannot suppress unrecognized start function");
  });
});

describe("thread-local variables", () => {
  /** Like wasm-ld's: the start puts the loading thread's block at 8. */
  const library = (name: string, ptr: "i32" | "i64", at = 8) => buildDylinkWat(`(module
    (import "env" "memory" (memory ${ptr === "i64" ? "i64 " : ""}1 100 shared))
    (import "env" "__memory_base" (global $memory ${ptr}))
    (global $base (export "__tls_base") (mut ${ptr}) (${ptr}.const 0))
    (global (export "__tls_size") ${ptr} (${ptr}.const 4))
    (global (export "__tls_align") ${ptr} (${ptr}.const 4))
    (func $init (export "__wasm_init_tls") (param ${ptr})
      local.get 0 global.set $base local.get 0 i32.const 42 i32.store)
    (func $start
      global.get $memory i32.load i32.eqz
      if
        global.get $memory i32.const 2 i32.store
        global.get $memory ${ptr}.const ${at} ${ptr}.add call $init
      end)
    (start $start)
    (func (export "get") (result i32) global.get $base i32.load)
    (func (export "set") (param i32) global.get $base local.get 0 i32.store))`,
  name, undefined, 0, 16, ptr === "i64" ? ["--enable-memory64"] : []);

  it.each([["i32", 4], ["i64", 8]] as const)("are each thread's own, and copied by fork (%s)", (ptr, ptrWidth) => {
    const process = loaderProcess({ ptrWidth }), one = process.thread(), other = process.thread();
    const loaded = one.load("tls.so", library(`tls-${ptr}`, ptr));
    expect(loaded.tlsBase).toBe(loaded.memoryBase + 8);
    call(loaded, "set", 99);
    other.libraries.catchUp(process.list(loaded), THREAD);
    const theirs = other.libraries.get("tls.so")!;
    expect([call(theirs, "get"), theirs.tlsBase]).toEqual([42, loaded.tlsBase]);
    call(theirs, "set", 7);
    expect([call(loaded, "get"), call(theirs, "get")]).toEqual([99, 7]);

    // A child of the other thread: `fork` restores its `__tls_base`.
    const child = process.copy(), thread = child.thread();
    thread.libraries.catchUp(process.list(loaded), COPIED);
    const copied = thread.libraries.get("tls.so")!;
    expect(call(copied, "get")).toBe(99);
    const global = (library: LoadedLibrary) => library.instance.exports.__tls_base as WebAssembly.Global;
    global(copied).value = global(theirs).value;
    thread.libraries.adoptForkingThreadBlocks();
    expect(call(copied, "get")).toBe(7);

    // Each unmaps its block when it ends, or when the library goes.
    const block = Number(global(theirs).value);
    expect(other.libraries.releaseThreadBlocks()).toEqual([]);
    expect([process.unmapped, process.mapped.has(block)]).toEqual([[block], false]);
    thread.libraries.remove(copied);
    expect(child.unmapped).toEqual([block, loaded.mapping!.address]);
  });

  it("must be in the library's memory", () => {
    const { load } = loaderProcess().thread();
    expect(() => load("outside.so", library("tls-outside", "i32", 16))).toThrow("is not in its memory");
    const globals = (names: string) => `(module (import "env" "memory" (memory 1 100 shared)) ${names})`;
    expect(() => load("incomplete.so", buildDylinkWat(
      globals('(global (export "__tls_size") i32 (i32.const 4)) (global (export "__tls_align") i32 (i32.const 4))'),
      "tls-incomplete", undefined, 0, 16))).toThrow("must export __tls_base");
  });
});

describe("a program that can fork", () => {
  const instrumented = (name: string, body: string, memorySize = 0) => buildInstrumentedDylinkWat(
    `(module (import "env" "memory" (memory 1 100 shared)) ${body})`, name, [], memorySize);
  const sideFork = '(import "env" "fork" (func $fork (result i32))) (func (export "side_fork") (result i32) call $fork)';

  it("registers its libraries under libc's numbers, and releases each once", () => {
    const owner = createTestForkActivationOwner(), process = loaderProcess();
    const { libraries, load } = process.thread(withOwner(owner.owner), { host_value: () => 16 });
    const one = load("one.so", instrumented("registered-one", sideFork));
    const other = load("other.so", instrumented("registered-other", `
      (import "env" "host_value" (func $host (result i32)))
      (import "env" "side_fork" (func $side_fork (result i32)))
      (func (export "sum") (result i32) call $host call $side_fork i32.add)`));
    expect(owner.registered).toEqual([one, other].map(({ recordGeneration, instance }) => ({ activationId: recordGeneration, instance })));
    expect(owner.prepares.map(({ known }) => known)).toEqual([false, false]);
    expect([call(one, "side_fork"), call(other, "sum")]).toEqual([-12, 4]);
    const second = createTestForkActivationOwner();
    process.thread(withOwner(second.owner)).libraries.catchUp(process.list(one), THREAD);
    expect(second.prepares.map(({ activationId, known }) => [activationId, known])).toEqual([[one.recordGeneration, true]]);
    libraries.remove(other);
    libraries.remove(one);
    expect(owner.unregistered).toEqual([other.recordGeneration, one.recordGeneration]);
    expect(owner.active.size).toBe(0);
  });

  it("releases a library that fails after it was registered", () => {
    const owner = createTestForkActivationOwner(), process = loaderProcess();
    const { load } = process.thread(withOwner(owner.owner));
    expect(() => load("failed.so", instrumented("registered-failed",
      '(func $start (export "trap") unreachable) (start $start)', 16))).toThrow(WebAssembly.RuntimeError);
    expect(owner.registered).toHaveLength(1);
    expect([owner.unregistered, process.mapped.size]).toEqual([[1], 0]);
  });

  it("wraps the final lazy imports before instantiation without collapsing duplicates", () => {
    const owner = createTestForkActivationOwner(), table: unknown[] = [];
    const observed: string[] = [];
    const wrapping: DylinkForkActivationOwner = {
      ...owner.owner,
      prepare(request) {
        const prepared = owner.owner.prepare(request);
        return {
          ...prepared,
          wrapImports: (imports) => new Proxy(prepared.wrapImports(imports), {
            get: (target, module: string) => typeof target[module] !== "object" ? target[module]
              : new Proxy(target[module], {
                get(namespace, name: string) {
                  const value = namespace[name];
                  if (module === "GOT.mem") observed.push(name);
                  if (name === "__indirect_function_table") table.push(value);
                  return value;
                },
              }),
          }),
        };
      },
    };
    const { load, options } = loaderProcess().thread({
      ...withOwner(wrapping),
      bindings: () => ({
        functions: new Map(), localFunctions: new Map(), providers: new Set(),
        globals: new Map([["mem:counter", { address: 6, relative: false }]]),
      }),
    });
    const library = load("lazy.so", instrumented("lazy-imports", `
      (import "env" "fork" (func $fork (result i32)))
      (import "env" "__indirect_function_table" (table 1 funcref))
      (import "GOT.mem" "counter" (global $first (mut i32)))
      (import "GOT.mem" "counter" (global $second (mut i32)))
      (func (export "sum") (result i32) global.get $first global.get $second i32.add)
      (func (export "side_fork") (result i32) call $fork)`));
    expect([observed, table]).toEqual([["counter", "counter"], [options.table]]);
    expect(call(library, "sum")).toBe(12);
  });

  it("does not look in the program for a function of the fork runtime", () => {
    const owner = createTestForkActivationOwner();
    const incomplete: DylinkForkActivationOwner = {
      ...owner.owner, prepare: (request) => ({ ...owner.owner.prepare(request), env: {} }),
    };
    const { load } = loaderProcess().thread(withOwner(incomplete), { fork: () => 1 });
    expect(() => load("fork.so", instrumented("runtime-incomplete", sideFork))).toThrow();
    expect(owner.unregistered).toEqual([1]);
  });

  const raw = (name: string) => buildDylinkWat('(module (func (export "value") (result i32) i32.const 17))', name);

  it("refuses a library without instrumentation", () => {
    const owner = createTestForkActivationOwner();
    const { load } = loaderProcess().thread(withOwner(owner.owner));
    expect(() => load("raw.so", raw("raw-in-forking"))).toThrow("requires complete ABI 43 side-boundary instrumentation");
    expect(owner.prepares).toEqual([]);
  });

  it("is not needed for one, nor is instrumentation in a program without fork", () => {
    expect(call(loaderProcess().thread().load("raw.so", raw("raw-alone")), "value")).toBe(17);
    const owner = createTestForkActivationOwner();
    const { load } = loaderProcess().thread({
      ...withOwner({ ...owner.owner, role: LIBRARY_ROLES.nonForking }),
      programExports: { [LOADER_FORK_STAND_IN]: () => -1 },
    });
    expect(call(load("raw.so", raw("raw-without-fork")), "value")).toBe(17);
    // The program's stand-in for fork fails.
    expect(call(load("fork.so", instrumented("fork-without-fork", sideFork)), "side_fork")).toBe(-1);
    const { load: ownerless } = loaderProcess().thread({ forkActivationOwnerUnavailableReason: "the registry is unavailable" });
    expect(() => ownerless("fork.so", instrumented("fork-ownerless", sideFork))).toThrow("the registry is unavailable");
  });

  it("refuses broken instrumentation before it prepares anything", () => {
    const stubs = WPK_FORK_REQUIRED_EXPORTS.map(({ name }) => `(func (export "${name}"))`).join("\n");
    const owner = createTestForkActivationOwner();
    const { load } = loaderProcess().thread(withOwner(owner.owner));
    const broken = (name: string, abi: number | null = ABI_VERSION) =>
      buildDylinkWat(`(module ${stubs})`, name, 0, 0, 0, [], [], abi);
    expect(() => load("broken.so", broken("broken-contract")))
      .toThrow(/invalid ABI 43 fork reconstruction contract: .*exception_codec.*imported_globals/);
    expect(() => load("stale.so", broken("broken-stale", ABI_VERSION - 1)))
      .toThrow(`declares ABI ${ABI_VERSION - 1}, but the host requires ABI ${ABI_VERSION}`);
    expect(() => load("unmarked.so", broken("broken-unmarked", null))).toThrow("missing __abi_version");
    expect(owner.prepares).toEqual([]);
  });

  it("keeps the main program's contract with its libraries", () => {
    const contract = { all: null, names: ["daemon"], because: "which forks." };
    const load = (wat: string, name: string, libraryContract: LibraryOptions["libraryContract"]) =>
      loaderProcess().thread({ libraryContract }, { daemon: () => {} }).load(`${name}.so`, buildDylinkWat(wat, name));
    expect(() => load('(module (func (export "f")))', "contract-plain", contract)).not.toThrow();
    for (const [wat, name] of [
      ['(module (import "env" "daemon" (func)))', "contract-imports"],
      ['(module (import "GOT.func" "daemon" (global (mut i32))))', "contract-pointer"],
    ] as const) {
      expect(() => load(wat, name, contract))
        .toThrow(`${name}.so: refused by the main program's fork contract: it imports daemon, which forks.`);
    }
    expect(() => load("(module)", "contract-all", { ...contract, all: "refused all." })).toThrow("contract-all.so: refused all.");
  });
});

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE] The loader
// creates an instance again when another thread grew the process's memory
// meanwhile. Resolving the import `tick` is part of creating the instance, so
// a grow there stands for the other thread's grow on any engine.
describe("side modules loaded while another thread grows the memory", () => {
  const PAGES = 4;
  async function load(wasmBytes: Uint8Array, overlaps: number, extra: Partial<LibraryOptions> = {}) {
    vi.stubGlobal("navigator", { userAgent: "AppleWebKit/605.1.15 Version/27.3 Safari/605.1.15" });
    vi.resetModules();
    try {
      const { WorkerLibraries } = await import("../src/program/dylink.ts");
      const memory = new WebAssembly.Memory({ initial: 1, maximum: PAGES, shared: true });
      let resolved = 0;
      const functions = new Map<string, Function>([["tick", () => 5]]);
      const get = functions.get.bind(functions);
      functions.get = (name) => {
        if (name === "tick" && resolved++ < overlaps) memory.grow(1);
        return get(name);
      };
      const { options } = loaderProcess({ memory }).thread({
        bindings: () => ({ functions: new Map([["env", functions]]), localFunctions: new Map(), globals: new Map(), providers: new Set() }),
        ...extra,
      });
      const { library } = new WorkerLibraries(options).load({ name: "libraced.so", recordGeneration: 41 }, wasmBytes);
      return { library, exports: library.instance.exports as Record<string, () => number>, options, resolved, pages: memory.buffer.byteLength / 65536 };
    } finally {
      vi.unstubAllGlobals();
      vi.resetModules();
    }
  }

  // The start adds to memory and to a global no export shows, so a second
  // run, or a run in an instance that is not the kept one, would be seen.
  const startModule = (name: string, start: string, more = "") => buildDylinkWat(`
    (module
      (import "env" "memory" (memory 1 100 shared))
      (import "env" "tick" (func $tick (result i32)))
      (import "env" "__memory_base" (global $base i32))
      (import "env" "__indirect_function_table" (table 1 funcref))
      (import "env" "__table_base" (global $table i32))
      (global $private (mut i32) (i32.const 0))
      (func ${start}
        global.get $base global.get $base i32.load i32.const 1 i32.add i32.store
        global.get $private i32.const 1 i32.add global.set $private)
      (start $start)
      (func $private_value ${more} (result i32) global.get $private)
      (elem (global.get $table) $private_value))
  `, name, undefined, 1, 4);

  for (const [name, start] of [
    ["wasm-ld's exported start", `$start (export "__wasm_init_memory")`],
    ["a start that is not exported", "$start"],
  ] as const) {
    for (const overlaps of [0, 1, PAGES - 1]) {
      it(`runs ${name} once, in the kept instance, after ${overlaps} overlapping grows`, async () => {
        const bytes = startModule(`raced-${start.length}-${overlaps}`, start, `(export "private_value")`);
        const { library, exports, options, resolved, pages } = await load(bytes, overlaps);
        expect(resolved).toBeGreaterThan(overlaps);
        expect(pages).toBe(1 + overlaps);
        expect(new DataView(options.memory.buffer).getInt32(library.memoryBase, true)).toBe(1);
        expect(exports.private_value!()).toBe(1);
        expect(options.table.get(library.tableBase)).toBe(exports.private_value);
      });
    }
  }

  it("defers the start of a module that exports nothing", async () => {
    const { library, options } = await load(startModule("raced-no-exports", "$start"), 1);
    expect(new DataView(options.memory.buffer).getInt32(library.memoryBase, true)).toBe(1);
  });

  it("still fails when the start function traps", async () => {
    const bytes = buildDylinkWat(`
      (module (import "env" "memory" (memory 1 100 shared))
        (import "env" "tick" (func (result i32)))
        (func $start unreachable) (start $start))
    `, "raced-trapping-start");
    await expect(load(bytes, 1)).rejects.toThrow(WebAssembly.RuntimeError);
  });

  it.skipIf(!hasCompiler())("initializes a compiled library's data and thread-local storage once", async () => {
    const bytes = buildSharedLib(`
      extern int tick(void);
      static int counter = 41;
      __thread int per_thread = 7;
      int next(void) { return ++counter + tick(); }
      int thread_value(void) { return ++per_thread; }
    `, "raced-compiled-side");
    const { exports, resolved, pages } = await load(bytes, PAGES - 1);
    expect(resolved).toBeGreaterThan(PAGES - 1);
    expect(pages).toBe(PAGES);
    expect(exports.next!()).toBe(47);
    expect(exports.thread_value!()).toBe(8);
  });

  it("wraps a fork-instrumented module's imports again for each instance", async () => {
    const bytes = buildInstrumentedDylinkWat(`
      (module
        (import "env" "memory" (memory 1 100 shared))
        (import "env" "tick" (func $tick (result i32)))
        (import "env" "fork" (func $fork (result i32)))
        (func (export "ticked") (result i32) call $tick)
        (func (export "side_fork") (result i32) call $fork))
    `, "raced-instrumented-side");
    const testOwner = createTestForkActivationOwner();
    const { library, exports, pages } = await load(bytes, 2, withOwner(testOwner.owner));
    expect(pages).toBe(3);
    expect(testOwner.wrappedImports).toHaveLength(3);
    expect(testOwner.registered.map(({ instance }) => instance)).toEqual([library.instance]);
    expect(exports.ticked!()).toBe(5);
  });
});
